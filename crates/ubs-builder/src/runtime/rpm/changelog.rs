// SPDX-License-Identifier: Apache-2.0

use std::path::Path;

use anyhow::{Result, ensure};

pub(super) const MAX_CHANGELOG_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn select<'a>(
    recipe: &str,
    sources: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let recipe_stem = Path::new(recipe).file_stem().and_then(|stem| stem.to_str());
    let mut fallback = None;
    let mut ambiguous = false;
    for source in sources {
        let Some(stem) = source.strip_suffix(".changes") else {
            continue;
        };
        if Some(stem) == recipe_stem {
            return Some(source);
        }
        ambiguous |= fallback.replace(source).is_some();
    }
    if ambiguous { None } else { fallback }
}

pub(super) fn convert(input: &[u8]) -> Result<Option<Vec<u8>>> {
    ensure!(
        input.len() <= MAX_CHANGELOG_BYTES,
        "OBS changelog exceeds {MAX_CHANGELOG_BYTES} bytes"
    );

    let mut output = Vec::new();
    let mut offset = 0;
    let mut record_start = None;
    for raw_line in input.split_inclusive(|&byte| byte == b'\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = line_content(raw_line);
        if line.len() >= 5
            && line.iter().all(|&byte| byte == b'-')
            && let Some(start) = record_start.replace(offset)
        {
            append_record(&input[start..line_start], &mut output)?;
        }
    }
    if let Some(start) = record_start {
        append_record(&input[start..], &mut output)?;
    }

    Ok((!output.is_empty()).then_some(output))
}

fn append_record(record: &[u8], output: &mut Vec<u8>) -> Result<()> {
    let mut parts = record.splitn(2, |&byte| byte == b'\n');
    let Some([weekday, month, day, year, author]) = parts.next().and_then(header_fields) else {
        return Ok(());
    };
    let Some(body) = parts.next().and_then(trim_blank_lines) else {
        return Ok(());
    };
    // RPM reads the spec as C strings, so a NUL would truncate a line.
    if author.contains(&0) || body.contains(&0) {
        return Ok(());
    }

    append(output, b"*")?;
    for field in [weekday, month] {
        append(output, b" ")?;
        append(output, field)?;
    }
    append(output, if day.len() == 1 { b" 0" } else { b" " })?;
    append(output, day)?;
    append(output, b" ")?;
    append(output, year)?;
    append(output, b" ")?;
    append_escaped(output, author)?;
    end_line(output, author)?;

    for raw_line in body.split_inclusive(|&byte| byte == b'\n') {
        let line = line_content(raw_line);
        let content = trim_start(line);
        if content.starts_with(b"#") || starts_rpm_statement(content) {
            // RPM recognizes statements even if indented and after expanding %%.
            // A text prefix also keeps RPM from discarding comment-only lines.
            append(output, &line[..line.len() - content.len()])?;
            append(output, b"- ")?;
            append_escaped(output, content)?;
            end_line(output, content)?;
        } else {
            if line.starts_with(b"*") || starts_rpm_section(line) {
                // RPM recognizes entry and section headers in column one.
                append(output, b" ")?;
            }
            append_escaped(output, line)?;
            end_line(output, line)?;
        }
    }
    Ok(())
}

fn header_fields(mut header: &[u8]) -> Option<[&[u8]; 5]> {
    let weekday = token(&mut header)?;
    if !matches!(
        weekday,
        b"Sun" | b"Mon" | b"Tue" | b"Wed" | b"Thu" | b"Fri" | b"Sat"
    ) {
        return None;
    }
    let month = token(&mut header)?;
    let max_day = match month {
        b"Feb" => 29,
        b"Apr" | b"Jun" | b"Sep" | b"Nov" => 30,
        b"Jan" | b"Mar" | b"May" | b"Jul" | b"Aug" | b"Oct" | b"Dec" => 31,
        _ => return None,
    };
    let day = token(&mut header)?;
    if day.len() > 2 || !(1..=max_day).contains(&decimal(day)?) {
        return None;
    }
    let mut time = token(&mut header)?.split(|&byte| byte == b':');
    for limit in [23, 59, 60] {
        let part = time.next()?;
        if part.len() != 2 || decimal(part)? > limit {
            return None;
        }
    }
    if time.next().is_some() {
        return None;
    }
    token(&mut header)?; // Time zone is not emitted.
    let year = token(&mut header)?;
    if year.len() != 4 || !(1990..3000).contains(&decimal(year)?) || token(&mut header)? != b"-" {
        return None;
    }
    let author = trim_start(header);
    let end = author.iter().rposition(|byte| !is_space(byte))?;
    Some([weekday, month, day, year, &author[..=end]])
}

fn token<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let bytes = trim_start(input);
    let end = bytes.iter().position(is_space).unwrap_or(bytes.len());
    let (token, rest) = bytes.split_at(end);
    *input = rest;
    (!token.is_empty()).then_some(token)
}

fn decimal(digits: &[u8]) -> Option<u16> {
    digits.iter().try_fold(0, |value, &byte| {
        byte.is_ascii_digit()
            .then(|| value * 10 + u16::from(byte - b'0'))
    })
}

fn trim_blank_lines(body: &[u8]) -> Option<&[u8]> {
    let first_content = body.iter().position(|byte| !is_space(byte))?;
    let last_content = body.iter().rposition(|byte| !is_space(byte))?;
    // Keep indentation and trailing spaces on the first and last content lines.
    let start = body[..first_content]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    let end = body[last_content..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(body.len(), |index| last_content + index + 1);
    Some(&body[start..end])
}

fn line_content(raw_line: &[u8]) -> &[u8] {
    raw_line
        .strip_suffix(b"\n")
        .map_or(raw_line, |line| line.strip_suffix(b"\r").unwrap_or(line))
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

fn starts_rpm_statement(content: &[u8]) -> bool {
    let Some(statement) = content.strip_prefix(b"%") else {
        return false;
    };
    // RPM recognizes these statement names if the next byte is not alphabetic.
    let end = statement
        .iter()
        .position(|byte| !byte.is_ascii_alphabetic())
        .unwrap_or(statement.len());
    matches!(
        &statement[..end],
        b"if"
            | b"ifarch"
            | b"ifnarch"
            | b"ifos"
            | b"ifnos"
            | b"elif"
            | b"elifarch"
            | b"elifos"
            | b"else"
            | b"endif"
            | b"include"
    )
}

fn starts_rpm_section(line: &[u8]) -> bool {
    // Section names begin with a percent and a letter; indentation is enough
    // here, and avoids depending on a particular RPM version's section list.
    matches!(line, [b'%', byte, ..] if byte.is_ascii_alphabetic())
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

fn append_escaped(output: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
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
    if backslashes % 2 != 0 {
        // Leave trailing backslashes literal rather than continuing a spec line.
        append(output, b" \n")
    } else {
        append(output, b"\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_CHANGELOG_BYTES, convert, select};

    const DIVIDER: &[u8] = b"-------------------------------------------------------------------\n";
    const HEADER: &[u8] = b"Wed Jan 01 12:34:56 UTC 2025 - Author Name <a@b.com>\n";
    const RPM_HEADER: &[u8] = b"* Wed Jan 01 2025 Author Name <a@b.com>\n";

    #[test]
    fn selects_exact_stem_even_when_other_candidates_precede_it() {
        assert_eq!(
            select(
                "/ubs-build/SOURCES/demo.extra.spec",
                ["demo.changes", "other.changes", "demo.extra.changes"]
            ),
            Some("demo.extra.changes")
        );
    }

    #[test]
    fn selects_unique_fallback() {
        assert_eq!(
            select("demo.spec", ["demo.changes.bak", "shared.changes"]),
            Some("shared.changes")
        );
    }

    #[test]
    fn rejects_ambiguous_or_missing_candidates() {
        assert_eq!(select("demo.spec", ["one.changes", "two.changes"]), None);
        assert_eq!(select("demo.spec", ["demo.spec", "demo.changes.bak"]), None);
    }

    #[test]
    fn converts_crlf_records_with_single_and_double_digit_days_in_order() -> anyhow::Result<()> {
        let input = b"preamble\r\n\
            -------------------------------------------------------------------\r\n\
            Sun\tJan  12\t01:02:03 CET 2025\x0b-\tNewer <new@example.com>\r\n\
            \r\n\
            - first  \r\n\
            \r\n\
            \x20\x20continued\t\r\n\
            \r\n\
            -------------------------------------------------------------------\r\n\
            Wed Jan 1 12:34:56 -0800 2025 - Older\r\n\
            - second";
        let expected = b"* Sun Jan 12 2025 Newer <new@example.com>\n\
            - first  \n\n\x20\x20continued\t\n\
            * Wed Jan 01 2025 Older\n- second\n";
        assert_eq!(convert(input)?.as_deref(), Some(expected.as_slice()));
        Ok(())
    }

    #[test]
    fn skips_whole_malformed_blocks_and_only_uses_pure_dash_dividers() -> anyhow::Result<()> {
        let input = [
            HEADER,
            b"- preamble entry\n",
            DIVIDER,
            b"broken header\n",
            HEADER,
            b"- not a record without a divider\n",
            DIVIDER,
            b"Wed Jan 32 12:34:56 UTC 2025 - Invalid Day\n- bad entry\n",
            DIVIDER,
            b"Wed Jan 01 not-a-time UTC 2025 - Invalid Time\n- bad entry\n",
            DIVIDER,
            HEADER,
            b"- first line\n-------------------- not a divider\n-\n- last line\n",
        ]
        .concat();
        let expected = [
            RPM_HEADER,
            b"- first line\n-------------------- not a divider\n-\n- last line\n",
        ]
        .concat();
        assert_eq!(convert(&input)?, Some(expected));
        Ok(())
    }

    #[test]
    fn escapes_percents_without_recoding_author_or_body() -> anyhow::Result<()> {
        let input = [
            DIVIDER,
            b"Wed Jan 01 12:34:56 UTC 2025 - Caf\xc3\xa9 \xff %packager\n",
            b"- invalid \xfe and 100%%; test %(echo unsafe)\n",
            b"% prep notes\n%prep\n\t%include /tmp/other.spec\n* subitem\n# issue\n- path ends in \\\n",
        ]
        .concat();
        let expected = b"* Wed Jan 01 2025 Caf\xc3\xa9 \xff %%packager\n\
            - invalid \xfe and 100%%%%; test %%(echo unsafe)\n\
            %% prep notes\n\x20%%prep\n\t- %%include /tmp/other.spec\n\
            \x20* subitem\n- # issue\n- path ends in \\ \n";
        assert_eq!(convert(&input)?.as_deref(), Some(expected.as_slice()));
        Ok(())
    }

    #[test]
    fn returns_none_without_a_complete_entry() -> anyhow::Result<()> {
        assert_eq!(convert(b"")?, None);
        assert_eq!(convert(&[HEADER, b"- lacks a divider\n"].concat())?, None);
        let input = [
            DIVIDER,
            HEADER,
            b" \n\t\n",
            DIVIDER,
            b"Thu Jan 02 13:37:42 UTC 2025 - \n- lacks an author\n",
            DIVIDER,
            b"Wed Jan 01 12:34:56 UTC 2025 - Author\0Name\n- unrepresentable header\n",
        ]
        .concat();
        assert_eq!(convert(&input)?, None);
        Ok(())
    }

    #[test]
    fn enforces_input_and_expanded_output_limits() -> anyhow::Result<()> {
        let mut input = [DIVIDER, HEADER, b"- "].concat();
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
