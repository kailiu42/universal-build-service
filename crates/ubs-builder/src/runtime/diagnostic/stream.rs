// SPDX-License-Identifier: Apache-2.0

use std::{
    cell::Cell,
    fs::File,
    io::{self as std_io, BufReader, Read, Seek, SeekFrom},
};

use super::{Budget, Reason, Result, charge, io};

const WINDOW_KIB: u32 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Codec {
    Raw,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
    Lzma,
}

struct Meter<R> {
    reader: R,
    bytes: u64,
    rejected: bool,
    remaining: u64,
}

impl<R: Read> Read for Meter<R> {
    fn read(&mut self, out: &mut [u8]) -> std_io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let limit = out.len().min((self.remaining + 1) as usize);
        let read = self.reader.read(&mut out[..limit])?;
        if read as u64 > self.remaining {
            self.rejected = true;
            return Err(std_io::Error::other("expansion budget"));
        }
        self.remaining -= read as u64;
        self.bytes += read as u64;
        Ok(read)
    }
}

pub(super) fn decode<T>(
    file: &mut File,
    offset: u64,
    end: u64,
    codec: Codec,
    budget: &mut Budget<'_>,
    parse: impl FnOnce(&mut dyn Read, &mut Budget<'_>) -> Result<T>,
) -> Result<(T, u64)> {
    let len = end.checked_sub(offset).ok_or(Reason::Malformed)?;
    let fixed_header = if codec == Codec::Gzip {
        Some(gzip_header(file, offset, len)?)
    } else {
        None
    };
    if fixed_header.is_some_and(|flags| flags & 0xe0 != 0) {
        return Err(Reason::Malformed);
    }
    file.seek(SeekFrom::Start(offset)).map_err(io)?;
    let mut input = BufReader::new(file.take(len));
    let value = match codec {
        Codec::Raw => consume(&mut input, budget, parse)?,
        Codec::Gzip => consume(flate2::bufread::GzDecoder::new(&mut input), budget, parse)?,
        Codec::Xz => consume(
            lzma_rust2::XzReader::new_mem_limit(&mut input, false, WINDOW_KIB),
            budget,
            parse,
        )?,
        Codec::Zstd => {
            let mut decoder = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
                &mut input,
                u64::from(WINDOW_KIB) * 1024,
            )
            .map_err(|_| Reason::Malformed)?;
            let value = consume(&mut decoder, budget, parse)?;
            if decoder.decoder.get_checksum_from_data().is_some()
                && decoder.decoder.get_checksum_from_data()
                    != decoder.decoder.get_calculated_checksum()
            {
                return Err(Reason::Malformed);
            }
            value
        }
        Codec::Bzip2 => consume(bzip2::bufread::BzDecoder::new(&mut input), budget, parse)?,
        Codec::Lzma => consume(
            lzma_rust2::LzmaReader::new_mem_limit(&mut input, WINDOW_KIB, None).map_err(io)?,
            budget,
            parse,
        )?,
    };
    let consumed = end - input.get_ref().limit() - input.buffer().len() as u64;
    if codec != Codec::Gzip && consumed != end {
        return Err(Reason::TrailingData);
    }
    Ok((value, consumed))
}

fn consume<T>(
    reader: impl Read,
    budget: &mut Budget<'_>,
    parse: impl FnOnce(&mut dyn Read, &mut Budget<'_>) -> Result<T>,
) -> Result<T> {
    let count: &Cell<u64> = budget.remaining;
    let mut reader = Meter {
        reader,
        bytes: 0,
        rejected: false,
        remaining: count.get(),
    };
    let value = parse(&mut reader, budget).and_then(|value| {
        if reader.read(&mut [0]).map_err(io)? == 0 {
            Ok(value)
        } else {
            Err(Reason::TrailingData)
        }
    });
    if reader.rejected {
        return Err(Reason::LimitBytes);
    }
    charge(count, reader.bytes)?;
    value
}

// Validate optional fields before giving the stream to flate2: its header
// reader collects zero-delimited strings, so do not expose an unbounded one.
fn gzip_header(file: &mut File, offset: u64, len: u64) -> Result<u8> {
    file.seek(SeekFrom::Start(offset)).map_err(io)?;
    let mut header = [0; 4096];
    let n = len.min(header.len() as u64) as usize;
    file.read_exact(&mut header[..n]).map_err(io)?;
    let header = &header[..n];
    if n < 10 {
        return Err(Reason::Truncated);
    }
    if header[..3] != [0x1f, 0x8b, 8] {
        return Err(Reason::Malformed);
    }
    let flags = header[3];
    let overrun = if len > n as u64 {
        Reason::Unsupported
    } else {
        Reason::Truncated
    };
    let mut rest = &header[10..];
    if flags & 4 != 0 {
        let [a, b, tail @ ..] = rest else {
            return Err(overrun);
        };
        rest = tail
            .get(usize::from(u16::from_le_bytes([*a, *b]))..)
            .ok_or(overrun)?;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            let end = rest.iter().position(|b| *b == 0).ok_or(overrun)?;
            rest = &rest[end + 1..];
        }
    }
    if flags & 2 != 0 && rest.len() < 2 {
        return Err(overrun);
    }
    Ok(flags)
}
