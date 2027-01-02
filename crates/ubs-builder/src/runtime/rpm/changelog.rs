// SPDX-License-Identifier: Apache-2.0

mod date;

use std::path::Path;

use anyhow::{Result, ensure};

pub(super) const MAX_CHANGELOG_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn select<'a>(
    recipe: &str,
    sources: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let recipe = Path::new(recipe).file_name()?.to_str()?;
    let recipe = service_basename(recipe);
    let stem = recipe.strip_suffix(".spec").unwrap_or(recipe);
    sources
        .into_iter()
        .filter_map(|source| {
            let name = service_basename(source);
            name.strip_suffix(".changes")?;
            // OBS looks for `<stem>.changes` anywhere in the normalized name,
            // trying successively shorter variants before using the fallback.
            let matched = std::iter::successors(Some(stem), |stem| {
                stem.rsplit_once(['-', '.']).map(|(prefix, _)| prefix)
            })
            .take_while(|stem| !stem.is_empty())
            .find(|&stem| {
                name.match_indices(".changes")
                    .any(|(index, _)| name[..index].ends_with(stem))
            })
            .map(str::len);
            Some((source, name, matched))
        })
        .min_by(|(a, an, am), (b, bn, bm)| {
            bm.cmp(am)
                .then_with(|| (an.len(), an).cmp(&(bn.len(), bn)))
                // Upstream picks the last alias after sorting raw names.
                .then_with(|| (b.len(), b).cmp(&(a.len(), a)))
        })
        .map(|(source, _, _)| source)
}

fn service_basename(name: &str) -> &str {
    name.strip_prefix("_service:")
        .and_then(|name| name.rsplit_once(':'))
        .map_or(name, |(_, basename)| basename)
}

pub(super) fn convert(input: &[u8]) -> Result<Option<Vec<u8>>> {
    ensure!(
        input.len() <= MAX_CHANGELOG_BYTES,
        "OBS changelog exceeds {MAX_CHANGELOG_BYTES} bytes"
    );

    let mut entries = Vec::new();
    let mut current = None::<(Entry<'_>, usize)>;
    let mut first_offset = None;
    let mut offset = 0;
    for raw in input.split_inclusive(|&byte| byte == b'\n') {
        let start = offset;
        offset += raw.len();
        let line = trim_end(raw);
        if line.is_empty() || line.contains(&0) {
            continue;
        }
        if let Some((date, author)) = date::parse(line) {
            let zone = *first_offset.get_or_insert_with(|| date.offset());
            let entry = Entry {
                day: date.rpm_day(zone),
                date: date.rpm_date(zone),
                author,
                body: &[],
            };
            if let Some((mut previous, body_start)) = current.replace((entry, offset)) {
                previous.body = &input[body_start..start];
                entries.push(previous);
            }
        }
    }
    if let Some((mut entry, start)) = current {
        entry.body = &input[start..];
        entries.push(entry);
    }

    // RPM rejects ascending calendar dates. Preserve all entries and keep the
    // source order within each day, even when the original times are out of order.
    if !entries.is_sorted_by(|a, b| a.day >= b.day) {
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.day));
    }
    let mut output = Vec::new();
    for entry in entries {
        entry.append_to(&mut output)?;
    }
    Ok((!output.is_empty()).then_some(output))
}

struct Entry<'a> {
    day: i32,
    date: [u8; 15],
    author: &'a [u8],
    body: &'a [u8],
}

impl Entry<'_> {
    fn append_to(self, output: &mut Vec<u8>) -> Result<()> {
        let mut body = self.body.split(|&byte| byte == b'\n').filter_map(|line| {
            if line.starts_with(b"--------------") || line.starts_with(b"========================")
            {
                return None;
            }
            let line = trim_end(line);
            (!line.is_empty() && !line.contains(&0)).then_some(line)
        });
        let Some(first) = body.next() else {
            return Ok(()); // RPM requires a description.
        };
        append(output, b"* ")?;
        append(output, &self.date)?;
        append(output, b" ")?;
        append_text_line(output, self.author)?;
        append_body(output, first, true)?;
        for line in body {
            append_body(output, line, false)?;
        }
        Ok(())
    }
}

fn append_body(output: &mut Vec<u8>, line: &[u8], first: bool) -> Result<()> {
    let content = trim_start(line);
    let indent = &line[..line.len() - content.len()];
    if let Some(bullet) = content.strip_prefix(b"*") {
        append(output, b"  * ")?;
        append_text_line(output, trim_start(bullet))
    } else if let Some(bullet) = content.strip_prefix(b"-") {
        if indent.is_empty() || first {
            append_text_line(output, content)
        } else {
            append(output, b"  - ")?;
            append_text_line(output, trim_start(bullet))
        }
    } else {
        append(
            output,
            if indent.starts_with(b"    ") {
                b"    "
            } else {
                b"  "
            },
        )?;
        append_body_text(output, content)
    }
}

fn append_body_text(output: &mut Vec<u8>, text: &[u8]) -> Result<()> {
    // RPM expands %% before examining section directives. Protect every
    // leading token, not just the first line of an entry.
    let escaped_prefix = if text.starts_with(b"%") {
        text.iter().position(is_space).unwrap_or(text.len())
    } else if let Some(rest) = text.strip_prefix(b"#") {
        1 + rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
    } else {
        0
    };
    if escaped_prefix == 0 {
        return append_text_line(output, text);
    }
    let (prefix, rest) = text.split_at(escaped_prefix);
    append(output, b"[")?;
    append_escaped(output, prefix)?;
    append(output, b"]")?;
    append_text_line(output, rest)
}

fn append_text_line(output: &mut Vec<u8>, text: &[u8]) -> Result<()> {
    append_escaped(output, text)?;
    end_line(output, text)
}

fn is_space(byte: &u8) -> bool {
    matches!(byte, b'\t'..=b'\r' | b' ')
}

fn trim_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !is_space(byte))
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn trim_end(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| !is_space(byte))
        .map_or(0, |i| i + 1);
    &bytes[..end]
}

fn check_capacity(output: &[u8], additional: usize) -> Result<()> {
    ensure!(
        additional <= MAX_CHANGELOG_BYTES - output.len(),
        "RPM changelog exceeds {MAX_CHANGELOG_BYTES} bytes"
    );
    Ok(())
}

fn append(output: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    check_capacity(output, bytes.len())?;
    output.extend_from_slice(bytes);
    Ok(())
}

fn append_escaped(output: &mut Vec<u8>, mut bytes: &[u8]) -> Result<()> {
    // RPM validates packaged metadata as UTF-8. Keep valid UTF-8 spans and
    // translate only invalid bytes from historical Latin-1.
    while let Err(error) = std::str::from_utf8(bytes) {
        let (valid, rest) = bytes.split_at(error.valid_up_to());
        append_escaped_utf8(output, valid)?;
        let (latin1, remaining) = rest.split_at(error.error_len().unwrap_or(rest.len()));
        for &byte in latin1 {
            let mut encoded = [0; 2];
            append(
                output,
                char::from(byte).encode_utf8(&mut encoded).as_bytes(),
            )?;
        }
        bytes = remaining;
    }
    append_escaped_utf8(output, bytes)
}

fn append_escaped_utf8(output: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let percents = bytes.iter().filter(|&&byte| byte == b'%').count();
    if percents == 0 {
        return append(output, bytes);
    }
    check_capacity(output, bytes.len() + percents)?;
    for chunk in bytes.split_inclusive(|&byte| byte == b'%') {
        output.extend_from_slice(chunk);
        if chunk.ends_with(b"%") {
            output.push(b'%');
        }
    }
    Ok(())
}

fn end_line(output: &mut Vec<u8>, line: &[u8]) -> Result<()> {
    let backslashes = line.iter().rev().take_while(|&&byte| byte == b'\\').count();
    // Keep backslashes literal rather than continuing a spec line.
    append(output, if backslashes % 2 == 0 { b"\n" } else { b" \n" })
}

#[cfg(test)]
mod tests {
    use super::{MAX_CHANGELOG_BYTES, convert, select};

    const HEADER: &[u8] = b"Wed Jan 01 12:34:56 UTC 2025 - Author Name <a@b.com>\n";
    const RPM_HEADER: &[u8] = b"* Wed Jan  1 2025 Author Name <a@b.com>\n";

    #[test]
    fn selects_exact_then_closest_ancestor_after_stripping_service_prefixes() {
        let sources = [
            "a.changes",
            "_service:src:glibc.changes",
            "glibc-utils.changes",
        ];
        assert_eq!(
            select("/tmp/_service:src:glibc-utils.spec", sources),
            Some("glibc-utils.changes")
        );
        assert_eq!(
            select("glibc-utils-devel.flavor.spec", sources),
            Some("glibc-utils.changes")
        );
        assert_eq!(
            select("glibc-i686.spec", sources),
            Some("_service:src:glibc.changes")
        );
        assert_eq!(select("glibcutils.spec", sources), Some("a.changes"));
    }

    #[test]
    fn selects_fallback_by_normalized_length_then_name() {
        assert_eq!(
            select("demo.spec", ["demo.changes.bak", "aa.changes", "z.changes"]),
            Some("z.changes")
        );
        assert_eq!(
            select("demo.spec", ["b.changes", "_service:tar_scm:a.changes"]),
            Some("_service:tar_scm:a.changes")
        );
        assert_eq!(select("demo.spec", ["demo.spec", "demo.changes.bak"]), None);
        assert_eq!(
            select("demo.spec", ["shared.changes"]),
            Some("shared.changes")
        );
    }

    #[test]
    fn selects_obs_substring_match_before_a_general_fallback() {
        let sources = ["a.changes", "cross-glibc.changes", "longer-glibc.changes"];
        assert_eq!(select("glibc.spec", sources), Some("cross-glibc.changes"));
        assert_eq!(
            select("glibc-utils.flavor.spec", sources),
            Some("cross-glibc.changes")
        );
        assert_eq!(
            select("glibc.spec", ["cross-glibc.changes", "glibc.changes"]),
            Some("glibc.changes")
        );
    }

    #[test]
    fn retains_date_like_prose_and_quoted_changelog_in_the_body() -> anyhow::Result<()> {
        let input = b"Wed Mar 12 10:00:00 UTC 2025 - Real Author <real@example.com>\n\
            - Update to version 2.0 (upstream release notes cover changes\n\
            \x20\x20from Jan 12 2024 until today)\n\
            - Imported spec changelog from Fedora:\n\
            \x20\x20* Thu Jan 01 2015 John Doe <john@example.org> - 1.2-1\n\
            \x20\x20- initial\n\
            - Next bullet\n\
            Tue Mar 11 10:00:00 UTC 2025 - Older <o@example.com>\n\
            - old\n";
        let expected = b"* Wed Mar 12 2025 Real Author <real@example.com>\n\
            - Update to version 2.0 (upstream release notes cover changes\n\
            \x20\x20from Jan 12 2024 until today)\n\
            - Imported spec changelog from Fedora:\n\
            \x20\x20* Thu Jan 01 2015 John Doe <john@example.org> - 1.2-1\n\
            \x20\x20- initial\n\
            - Next bullet\n\
            * Tue Mar 11 2025 Older <o@example.com>\n\
            - old\n";
        assert_eq!(convert(input)?.as_deref(), Some(expected.as_slice()));
        Ok(())
    }

    #[test]
    fn normalizes_lines_and_protects_all_rpm_body_syntax() -> anyhow::Result<()> {
        let input = [
            HEADER,
            b"\r\n-------------- dash separator\r\n======================== equals separator\r\n",
            b"  - first  \r\n- 100% and %{name}\r\n\r\n*subitem\r\n    *   nested\r\n",
            b"  -   continuation\r\ntext here\r\n      keep four\r\n",
            b"%prep\r\n   %build  arguments \t\r\n    %changelog\r\n\t%include file\r\n#42 bug\r\n    # issue\r\n",
            b"- trailing backslash \\\n",
        ].concat();
        let expected = [
            RPM_HEADER,
            b"- first\n- 100%% and %%{name}\n  * subitem\n  * nested\n",
            b"  - continuation\n  text here\n    keep four\n",
            b"  [%%prep]\n  [%%build]  arguments\n    [%%changelog]\n  [%%include] file\n  [#42] bug\n    [#] issue\n",
            b"- trailing backslash \\ \n",
        ].concat();
        assert_eq!(convert(&input)?, Some(expected));
        Ok(())
    }

    #[test]
    fn retains_latin1_and_orders_days_without_reordering_entries_on_the_same_day()
    -> anyhow::Result<()> {
        let input = b"------------------------\r\n\
            * Fri Jan  1 01:00:00 CET 2025 - M\xfcller %packager <m@example.com>\r\n\
            - first: Bj\xf8rn\n\
            Wed Jan 1 23:45:00 UTC 2025 - Bj\xf8rn <b@example.com>\n\
            - newer timestamp in an older entry\n\
            Wed Jan  1 00:00:00 CET 2025 - Same Day <s@example.com>\n\
            - d\xc3\xa9j\xc3\xa0 vu on January 1\n";
        let expected = [
            "* Thu Jan  2 2025 Bjørn <b@example.com>\n- newer timestamp in an older entry\n"
                .as_bytes(),
            "* Wed Jan  1 2025 Müller %%packager <m@example.com>\n- first: Bjørn\n".as_bytes(),
            "* Wed Jan  1 2025 Same Day <s@example.com>\n- déjà vu on January 1\n".as_bytes(),
        ]
        .concat();
        assert_eq!(convert(input)?, Some(expected));
        Ok(())
    }

    #[test]
    fn returns_none_for_empty_or_headerless_input() -> anyhow::Result<()> {
        assert_eq!(convert(b"")?, None);
        assert_eq!(
            convert(b"\t\r\n--------------------\r\nnot a header\n")?,
            None
        );
        assert_eq!(convert(HEADER)?, None);
        Ok(())
    }

    #[test]
    fn enforces_input_and_expanded_output_limits() -> anyhow::Result<()> {
        let mut input = [HEADER, b"- "].concat();
        let percent_count = 128;
        input.resize(input.len() + percent_count, b'%');
        let remaining = MAX_CHANGELOG_BYTES - RPM_HEADER.len() - b"- \n".len() - 2 * percent_count;
        input.resize(input.len() + remaining, b'x');
        assert_eq!(
            convert(&input)?.map(|bytes| bytes.len()),
            Some(MAX_CHANGELOG_BYTES)
        );

        input.push(b'%');
        let error = convert(&input).expect_err("percent expansion exceeds the output cap");
        assert!(error.to_string().contains("RPM changelog exceeds"));

        input.resize(MAX_CHANGELOG_BYTES + 1, b'x');
        let error = convert(&input).expect_err("oversized input");
        assert!(error.to_string().contains("OBS changelog exceeds"));
        Ok(())
    }
}
