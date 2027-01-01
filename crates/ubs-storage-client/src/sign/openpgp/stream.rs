//! Incremental OpenPGP v4 hashing and cleartext framing.

use std::io::{self, Read, Write};

use pgp::packet::SignatureConfig;
use sha2::{Digest as _, Sha256};
use tonic::Status;

use super::Digest;

const CHUNK_SIZE: usize = 32 * 1024;

pub(super) fn binary_digest(
    config: &SignatureConfig,
    source: &mut impl Read,
) -> Result<Digest, Status> {
    let mut buffer = [0; CHUNK_SIZE];
    let mut hasher = Sha256::new();
    loop {
        let n = read(source, &mut buffer)?;
        if n == 0 {
            return finish(hasher, config);
        }
        hasher.update(&buffer[..n]);
    }
}

pub(super) fn cleartext_digest(
    config: &SignatureConfig,
    source: &mut impl Read,
    output: &mut impl Write,
) -> Result<(Digest, Digest), Status> {
    let mut hasher = Sha256::new();
    let mut original = Sha256::new();
    let mut before_whitespace = None;
    let mut after_cr = false;
    let mut line_start = true;

    utf8_chunks(source, |chunk| {
        original.update(chunk);
        for segment in chunk.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
            if after_cr {
                // The hash already has the newline. Preserve CRLF in armor, but convert an
                // isolated CR to LF so dash escaping and the armor separator stay unambiguous.
                after_cr = false;
                if segment == b"\n" {
                    write_cleartext(output, b"\r\n")?;
                    continue;
                }
                write_cleartext(output, b"\n")?;
            }

            let (text, ending) = match segment.split_last() {
                Some((&ending, text)) if matches!(ending, b'\r' | b'\n') => (text, Some(ending)),
                _ => (segment, None),
            };
            let end = text
                .iter()
                .rposition(|byte| !matches!(byte, b' ' | b'\t'))
                .map_or(0, |pos| pos + 1);
            if end != 0 {
                before_whitespace = None;
                hasher.update(&text[..end]);
            }
            if let Some(ending) = ending {
                if let Some(checkpoint) = before_whitespace.take() {
                    hasher = checkpoint;
                }
                hasher.update(b"\r\n");
                after_cr = ending == b'\r';
            } else if end < text.len() {
                // A run of spaces/tabs may exceed the buffer. Hash it speculatively instead
                // of storing it; restore the checkpoint only if the run ends at a line break.
                before_whitespace.get_or_insert_with(|| hasher.clone());
                hasher.update(&text[end..]);
            }

            if line_start && text.starts_with(b"-") {
                write_cleartext(output, b"- ")?;
            }
            write_cleartext(output, text)?;
            if ending == Some(b'\n') {
                write_cleartext(output, b"\n")?;
            }
            line_start = ending.is_some();
        }
        Ok(())
    })?;
    if after_cr {
        write_cleartext(output, b"\n")?;
    }

    let digest = finish(before_whitespace.unwrap_or(hasher), config)?;
    Ok((digest, original.finalize().into()))
}

fn utf8_chunks(
    source: &mut impl Read,
    mut consume: impl FnMut(&[u8]) -> Result<(), Status>,
) -> Result<(), Status> {
    let mut buffer = [0; CHUNK_SIZE];
    let mut carry = 0;
    loop {
        let n = read(source, &mut buffer[carry..])?;
        if n == 0 {
            return if carry == 0 {
                Ok(())
            } else {
                Err(utf8_error())
            };
        }
        let filled = carry + n;
        let valid = match str::from_utf8(&buffer[..filled]) {
            Ok(_) => filled,
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err(utf8_error()),
        };
        if valid != 0 {
            consume(&buffer[..valid])?;
        }
        buffer.copy_within(valid..filled, 0);
        carry = filled - valid;
    }
}

fn utf8_error() -> Status {
    Status::invalid_argument("OpenPGP cleartext input is not UTF-8")
}

fn read(source: &mut impl Read, buffer: &mut [u8]) -> Result<usize, Status> {
    loop {
        match source.read(buffer) {
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(Status::internal(format!("reading OpenPGP input: {error}"))),
        }
    }
}

pub(super) fn write_cleartext(output: &mut impl Write, bytes: &[u8]) -> Result<(), Status> {
    output
        .write_all(bytes)
        .map_err(|error| Status::internal(format!("writing OpenPGP cleartext: {error}")))
}

pub(super) fn finish(hasher: Sha256, config: &SignatureConfig) -> Result<Digest, Status> {
    // Keep a concrete, checkpointable hasher while streaming the input.
    // Let rPGP append the signature fields and trailer once the input is complete.
    let mut hasher: Box<dyn sha2::digest::DynDigest + Send> = Box::new(hasher);
    let trailer = config
        .hash_signature_data(&mut hasher)
        .and_then(|len| config.trailer(len))
        .map_err(|_| Status::internal("could not hash OpenPGP signature metadata"))?;
    hasher.update(&trailer);
    let mut digest = [0; 32];
    hasher
        .finalize_into_reset(&mut digest)
        .map_err(|_| Status::internal("invalid OpenPGP digest length"))?;
    Ok(digest)
}
