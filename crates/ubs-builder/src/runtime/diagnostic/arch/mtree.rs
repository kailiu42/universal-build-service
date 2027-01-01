// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};

use super::super::stream::gzip_bytes;
use super::super::tar::Kind;
use super::super::{Budget, MAX_PATH, Reason, Result, io, path};

// A path and a link target can each use four bytes per decoded byte.
const MAX_LINE: usize = 8 * MAX_PATH + 512;

pub(super) struct Fact {
    pub(super) kind: Kind,
    pub(super) mode: u64,
    pub(super) uid: u64,
    pub(super) gid: u64,
    pub(super) mtime: i128,
    pub(super) size: u64,
    pub(super) target: Option<Vec<u8>>,
    pub(super) sha256: [u8; 32],
    pub(super) md5: Option<[u8; 16]>,
}

pub(super) fn verify(
    contents: &[u8],
    files: &BTreeMap<Vec<u8>, Fact>,
    budget: &mut Budget<'_>,
) -> Result<()> {
    gzip_bytes(contents, budget, |reader, budget| {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        if !read_record(&mut reader, &mut line)? {
            return Err(Reason::Truncated);
        }
        if line != b"#mtree" {
            return Err(Reason::Malformed);
        }

        let mut defaults = Defaults::default();
        let mut covered = BTreeSet::new();
        while read_record(&mut reader, &mut line)? {
            let mut words = line
                .split(|&b| matches!(b, b' ' | b'\t'))
                .filter(|word| !word.is_empty());
            let Some(first) = words.next() else { continue };
            if first.starts_with(b"#") {
                continue;
            }
            budget.entry()?;
            match first {
                b"/set" => defaults.directive(words, true)?,
                b"/unset" => defaults.directive(words, false)?,
                _ => {
                    let record = Record::parse(words)?;
                    let kind = record
                        .attrs
                        .kind
                        .or(defaults.kind)
                        .ok_or(Reason::Malformed)?;
                    let decoded = unescape(first)?;
                    let name = record_path(&decoded, kind)?;
                    let (key, fact) = files.get_key_value(name).ok_or(Reason::BindingMismatch)?;
                    if !covered.insert(key.as_slice()) {
                        return Err(Reason::DuplicateKey);
                    }
                    record.verify(&defaults, kind, fact, files)?;
                }
            }
        }
        if covered.len() != files.len() {
            return Err(Reason::BindingMismatch);
        }
        Ok(())
    })
}

fn read_record(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool> {
    line.clear();
    let count = Read::take(reader, (MAX_LINE + 1) as u64)
        .read_until(b'\n', line)
        .map_err(io)?;
    match count {
        0 => Ok(false),
        count if count > MAX_LINE => Err(Reason::LimitBytes),
        _ if line.pop() == Some(b'\n') => Ok(true),
        _ => Err(Reason::Truncated),
    }
}

#[derive(Clone, Copy)]
enum Key {
    Type,
    Mode,
    Uid,
    Gid,
    Time,
    Size,
    Link,
    Sha256,
    Md5,
}

impl Key {
    fn register(name: &[u8], seen: &mut u16) -> Result<Self> {
        let key = match name {
            b"type" => Self::Type,
            b"mode" => Self::Mode,
            b"uid" => Self::Uid,
            b"gid" => Self::Gid,
            b"time" => Self::Time,
            b"size" => Self::Size,
            b"link" => Self::Link,
            b"sha256digest" => Self::Sha256,
            b"md5digest" => Self::Md5,
            _ => return Err(Reason::Unsupported),
        };
        let bit = 1 << key as u8;
        if *seen & bit != 0 {
            return Err(Reason::DuplicateKey);
        }
        *seen |= bit;
        Ok(key)
    }
}

#[derive(Default)]
struct Defaults {
    kind: Option<Kind>,
    mode: Option<u64>,
    uid: Option<u64>,
    gid: Option<u64>,
}

impl Defaults {
    fn set(&mut self, key: Key, value: &[u8]) -> Result<()> {
        match key {
            Key::Type => {
                self.kind = Some(match value {
                    b"file" => Kind::File,
                    b"dir" => Kind::Directory,
                    b"link" => Kind::Symlink,
                    _ => return Err(Reason::Unsupported),
                });
            }
            Key::Mode => {
                let mode = number(value, 8)?;
                if mode > 0o7777 {
                    return Err(Reason::Malformed);
                }
                self.mode = Some(mode);
            }
            Key::Uid => self.uid = Some(number(value, 10)?),
            Key::Gid => self.gid = Some(number(value, 10)?),
            _ => return Err(Reason::Unsupported),
        }
        Ok(())
    }

    fn directive<'a>(
        &mut self,
        mut words: impl Iterator<Item = &'a [u8]>,
        set: bool,
    ) -> Result<()> {
        let first = words.next().ok_or(Reason::Malformed)?;
        if !set && first == b"all" {
            if words.next().is_some() {
                return Err(Reason::Malformed);
            }
            *self = Self::default();
            return Ok(());
        }
        let mut seen = 0;
        for word in std::iter::once(first).chain(words) {
            if set {
                let (name, value) = assignment(word)?;
                self.set(Key::register(name, &mut seen)?, value)?;
            } else {
                match Key::register(word, &mut seen)? {
                    Key::Type => self.kind = None,
                    Key::Mode => self.mode = None,
                    Key::Uid => self.uid = None,
                    Key::Gid => self.gid = None,
                    _ => return Err(Reason::Unsupported),
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Record<'a> {
    attrs: Defaults,
    mtime: Option<i128>,
    size: Option<u64>,
    link: Option<&'a [u8]>,
    sha256: Option<[u8; 32]>,
    md5: Option<[u8; 16]>,
}

impl<'a> Record<'a> {
    fn parse(words: impl Iterator<Item = &'a [u8]>) -> Result<Self> {
        let mut record = Self::default();
        let mut seen = 0;
        for word in words {
            let (name, value) = assignment(word)?;
            match Key::register(name, &mut seen)? {
                Key::Time => record.mtime = Some(mtime(value)?),
                Key::Size => record.size = Some(number(value, 10)?),
                Key::Link => record.link = Some(value),
                Key::Sha256 => record.sha256 = Some(digest(value)?),
                Key::Md5 => record.md5 = Some(digest(value)?),
                key => record.attrs.set(key, value)?,
            }
        }
        Ok(record)
    }

    fn verify(
        self,
        defaults: &Defaults,
        kind: Kind,
        fact: &Fact,
        files: &BTreeMap<Vec<u8>, Fact>,
    ) -> Result<()> {
        let mode = self.attrs.mode.or(defaults.mode).ok_or(Reason::Malformed)?;
        let uid = self.attrs.uid.or(defaults.uid).ok_or(Reason::Malformed)?;
        let gid = self.attrs.gid.or(defaults.gid).ok_or(Reason::Malformed)?;
        let time = self.mtime.ok_or(Reason::Malformed)?;
        let fact_kind = if fact.kind == Kind::Hardlink {
            Kind::File
        } else {
            fact.kind
        };
        if (kind, mode, uid, gid, time) != (fact_kind, fact.mode, fact.uid, fact.gid, fact.mtime) {
            return Err(Reason::BindingMismatch);
        }

        match kind {
            Kind::File => {
                if self.link.is_some() || (self.sha256.is_none() && self.md5.is_none()) {
                    return Err(Reason::Malformed);
                }
                let size = self.size.ok_or(Reason::Malformed)?;
                // Native mtree describes each hardlink name as a regular file.
                let content = if fact.kind == Kind::Hardlink {
                    fact.target
                        .as_deref()
                        .and_then(|target| files.get(target))
                        .filter(|target| target.kind == Kind::File)
                        .ok_or(Reason::BindingMismatch)?
                } else {
                    fact
                };
                if size != content.size
                    || self.sha256.is_some_and(|hash| hash != content.sha256)
                    || self.md5.is_some_and(|hash| Some(hash) != content.md5)
                {
                    return Err(Reason::BindingMismatch);
                }
            }
            Kind::Directory | Kind::Symlink => {
                if self.size.is_some() || self.sha256.is_some() || self.md5.is_some() {
                    return Err(Reason::Malformed);
                }
                if kind == Kind::Symlink {
                    let link = unescape(self.link.ok_or(Reason::Malformed)?)?;
                    if Some(link.as_ref()) != fact.target.as_deref() {
                        return Err(Reason::BindingMismatch);
                    }
                } else if self.link.is_some() {
                    return Err(Reason::Malformed);
                }
            }
            _ => return Err(Reason::Unsupported),
        }
        Ok(())
    }
}

fn assignment(word: &[u8]) -> Result<(&[u8], &[u8])> {
    let split = word
        .iter()
        .position(|&b| b == b'=')
        .ok_or(Reason::Malformed)?;
    let (name, value) = (&word[..split], &word[split + 1..]);
    if name.is_empty() || value.is_empty() {
        return Err(Reason::Malformed);
    }
    Ok((name, value))
}

fn number(bytes: &[u8], radix: u64) -> Result<u64> {
    if bytes.is_empty() {
        return Err(Reason::Malformed);
    }
    bytes.iter().try_fold(0_u64, |n, &byte| {
        let digit = u64::from(byte.wrapping_sub(b'0'));
        if digit >= radix {
            return Err(Reason::Malformed);
        }
        n.checked_mul(radix)
            .and_then(|n| n.checked_add(digit))
            .ok_or(Reason::Malformed)
    })
}

fn mtime(bytes: &[u8]) -> Result<i128> {
    let (seconds, nanos) = match bytes.iter().position(|&b| b == b'.') {
        Some(split) => {
            let fraction = &bytes[split + 1..];
            if fraction.len() > 9 {
                return Err(Reason::Malformed);
            }
            // Libarchive prints an unpadded integer nanosecond field, unlike PAX.
            (&bytes[..split], number(fraction, 10)?)
        }
        None => (bytes, 0),
    };
    let seconds = if let Some(magnitude) = seconds.strip_prefix(b"-") {
        if nanos != 0 {
            // The sign conventions of PAX producers differ for pre-epoch times.
            return Err(Reason::Unsupported);
        }
        -i128::from(number(magnitude, 10)?)
    } else {
        i128::from(number(seconds, 10)?)
    };
    Ok(seconds * 1_000_000_000 + i128::from(nanos))
}

fn digest<const N: usize>(value: &[u8]) -> Result<[u8; N]> {
    let mut hash = [0; N];
    hex::decode_to_slice(value, &mut hash).map_err(|_| Reason::Malformed)?;
    Ok(hash)
}

fn record_path(name: &[u8], kind: Kind) -> Result<&[u8]> {
    if kind == Kind::Directory && matches!(name, b"." | b"./") {
        return Ok(b".");
    }
    // Relative bare names in classic mtree can depend on a directory stack.
    if !name.starts_with(b"./") {
        return Err(Reason::Unsupported);
    }
    if kind != Kind::Directory && name.ends_with(b"/") {
        return Err(Reason::Malformed);
    }
    path(name)
}

fn unescape(word: &[u8]) -> Result<Cow<'_, [u8]>> {
    let forbidden = |byte: u8| byte.is_ascii_control() || matches!(byte, b'#' | b'=');
    let Some(first) = word.iter().position(|&b| b == b'\\') else {
        if word.len() > MAX_PATH {
            return Err(Reason::LimitPath);
        }
        if word.iter().copied().any(forbidden) {
            return Err(Reason::Malformed);
        }
        return Ok(Cow::Borrowed(word));
    };
    if first >= MAX_PATH {
        return Err(Reason::LimitPath);
    }
    if word[..first].iter().copied().any(forbidden) {
        return Err(Reason::Malformed);
    }
    let mut decoded = Vec::with_capacity(word.len().min(MAX_PATH));
    decoded.extend_from_slice(&word[..first]);
    let mut tail = &word[first..];
    while let Some((&byte, rest)) = tail.split_first() {
        if decoded.len() == MAX_PATH {
            return Err(Reason::LimitPath);
        }
        if byte == b'\\' {
            let [
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ] = rest
            else {
                return Err(Reason::Malformed);
            };
            let value = (a - b'0') * 64 + (b - b'0') * 8 + (c - b'0');
            if value.is_ascii_control() || value == b'\\' {
                return Err(Reason::Malformed);
            }
            decoded.push(value);
            tail = after;
        } else {
            if forbidden(byte) {
                return Err(Reason::Malformed);
            }
            decoded.push(byte);
            tail = rest;
        }
    }
    Ok(Cow::Owned(decoded))
}

#[cfg(test)]
mod tests {
    use super::{Reason, mtime};

    #[test]
    fn mtree_time_uses_unpadded_nanoseconds() {
        assert_eq!(
            mtime(b"1234567890.100").ok(),
            Some(1_234_567_890_000_000_100)
        );
        assert_eq!(mtime(b"-1").ok(), Some(-1_000_000_000));
        assert!(matches!(mtime(b"-1.876543211"), Err(Reason::Unsupported)));
    }
}
