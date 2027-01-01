//! Parses SVR4 newc archives without extracting members to disk.

use anyhow::{Context, Result, ensure};

const MAGIC_LEN: usize = 6;
const HEADER_LEN: usize = MAGIC_LEN + 13 * 8;

/// Visit each member in archive order without extracting anything to disk.
pub(crate) fn for_each_member<'archive>(
    mut input: &'archive [u8],
    mut visit: impl FnMut(&'archive str, &'archive [u8]) -> Result<()>,
) -> Result<()> {
    loop {
        let header = take(&mut input, HEADER_LEN, "header")?;
        let (size, name_size) = member_sizes(header)?;
        let name_field = take(&mut input, name_size, "member name")?;
        let name_end = name_field
            .iter()
            .position(|&byte| byte == 0)
            .context("cpio member name is missing its NUL terminator")?;
        ensure!(name_end != 0, "cpio member name is empty");
        ensure!(
            name_field[name_end..].iter().all(|&byte| byte == 0),
            "cpio member name has non-NUL bytes after its terminator"
        );
        let name =
            str::from_utf8(&name_field[..name_end]).context("cpio member name is not UTF-8")?;
        take_padding(&mut input, HEADER_LEN + name_size)?;

        if name == "TRAILER!!!" {
            ensure!(size == 0, "cpio trailer has a data payload");
            ensure!(
                input.iter().all(|&byte| byte == 0),
                "unexpected data after cpio trailer"
            );
            return Ok(());
        }

        let data = take(&mut input, size, "member data")?;
        take_padding(&mut input, size)?;
        visit(name, data)?;
    }
}

fn member_sizes(header: &[u8]) -> Result<(usize, usize)> {
    let (magic, fields) = header.split_at(MAGIC_LEN);
    ensure!(
        matches!(magic, b"070701" | b"070702"),
        "invalid cpio magic (expected newc 070701 or 070702)"
    );
    let mut values = [0_u32; 13];
    for (value, field) in values.iter_mut().zip(fields.as_chunks::<8>().0) {
        *value = field
            .iter()
            .try_fold(0, |value, &byte| {
                Some((value << 4) | char::from(byte).to_digit(16)?)
            })
            .context("invalid hexadecimal cpio header field")?;
    }
    let [_, _, _, _, _, _, size, _, _, _, _, name_size, _] = values;
    Ok((size as usize, name_size as usize))
}

fn take<'input>(input: &mut &'input [u8], len: usize, field: &str) -> Result<&'input [u8]> {
    let (value, rest) = input
        .split_at_checked(len)
        .with_context(|| format!("truncated cpio {field}"))?;
    *input = rest;
    Ok(value)
}

fn take_padding(input: &mut &[u8], len: usize) -> Result<()> {
    // Headers, payloads and subsequent headers all start at four-byte boundaries.
    take(input, (4 - len % 4) % 4, "padding")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(archive: &mut Vec<u8>, magic: &[u8; 6], name_field: &[u8], data: &[u8]) {
        archive.extend_from_slice(magic);
        let check = if magic == b"070702" {
            data.iter().copied().map(u32::from).sum()
        } else {
            0
        };
        for field in [
            0,
            0o100644,
            123,
            456,
            1,
            789,
            data.len() as u32,
            0,
            0,
            0,
            0,
            name_field.len() as u32,
            check,
        ] {
            archive.extend_from_slice(format!("{field:08x}").as_bytes());
        }
        archive.extend_from_slice(name_field);
        archive.resize(archive.len().next_multiple_of(4), 0);
        archive.extend_from_slice(data);
        archive.resize(archive.len().next_multiple_of(4), 0);
    }

    #[test]
    fn visits_names_and_exact_payloads_in_archive_order() -> Result<()> {
        let mut archive = Vec::new();
        member(&mut archive, b"070701", b"a&\"<\t.rpm\0\0", b"abc");
        member(&mut archive, b"070702", b".errors\0", b"hello");
        member(&mut archive, b"070701", b"TRAILER!!!\0", b"");
        archive.resize(archive.len().next_multiple_of(512), 0);

        let mut members = Vec::new();
        for_each_member(&archive, |name, data| {
            members.push((name, data));
            Ok(())
        })?;
        assert_eq!(
            members,
            [
                ("a&\"<\t.rpm", b"abc".as_slice()),
                (".errors", b"hello".as_slice())
            ]
        );
        Ok(())
    }

    #[test]
    fn rejects_incomplete_or_malformed_archives() {
        let mut archive = Vec::new();
        member(&mut archive, b"070701", b"a.rpm\0", b"abc");
        member(&mut archive, b"070701", b"TRAILER!!!\0", b"");
        for end in 0..archive.len() {
            let error =
                for_each_member(&archive[..end], |_, _| Ok(())).expect_err("truncated archive");
            assert!(error.to_string().contains("truncated"), "{end}: {error}");
        }
        for (offset, byte, expected) in [
            (0, b'x', "invalid cpio magic"),
            (MAGIC_LEN, b'+', "invalid hexadecimal cpio header field"),
            (HEADER_LEN + b"a.rpm".len(), b'x', "missing its NUL"),
        ] {
            let original = std::mem::replace(&mut archive[offset], byte);
            let error = for_each_member(&archive, |_, _| Ok(())).expect_err("malformed archive");
            assert!(error.to_string().contains(expected), "{error}");
            archive[offset] = original;
        }
    }
}
