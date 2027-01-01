// SPDX-License-Identifier: Apache-2.0

use std::io::Write;

use md5::Md5;
use rpm::{Header, HeaderEntry, IndexData, IndexSignatureTag, IndexTag, Lead, PackageMetadata};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};

use super::{BASE, Fixture, Format, MAIN_NAME, gzip, single};

pub(super) fn package(name: &str, input: Fixture<'_>) -> Vec<u8> {
    let member = CpioMember {
        mode: 0o100_000 | input.mode,
        ..CpioMember::regular("./usr/bin/fixture", input.content.as_bytes())
    };
    package_from_members(name, input, &[member], FileTags::default())
}

#[derive(Default)]
struct FileTags<'a> {
    manifest: bool,
    digests: Option<&'a [&'a str]>,
    algorithm: Option<u32>,
}

fn package_from_members(
    name: &str,
    input: Fixture<'_>,
    members: &[CpioMember<'_>],
    files: FileTags<'_>,
) -> Vec<u8> {
    let mut payload = Vec::new();
    for member in members {
        cpio(&mut payload, *member);
    }
    cpio(
        &mut payload,
        CpioMember {
            inode: 0,
            mode: 0,
            ..CpioMember::regular("TRAILER!!!", b"")
        },
    );

    let string = |tag, value: &str| HeaderEntry::new(tag, IndexData::StringTag(value.to_owned()));
    let mut tags = vec![
        string(1000, name),     // NAME
        string(1001, "1"),      // VERSION
        string(1002, "1"),      // RELEASE
        string(1014, "MIT"),    // LICENSE
        string(1022, "x86_64"), // ARCH
        string(1124, "cpio"),   // PAYLOADFORMAT
        string(1125, "gzip"),   // PAYLOADCOMPRESSOR
        HeaderEntry::new(1004, IndexData::I18NString(vec![input.description.into()])),
        // Bind the uncompressed cpio only, leaving the gzip header unbound.
        HeaderEntry::new(5093, IndexData::Int32(vec![8])), // PAYLOADDIGESTALGO (SHA-256)
        HeaderEntry::new(
            5097, // PAYLOADDIGESTALT
            IndexData::StringArray(vec![hex::encode(Sha256::digest(&payload))]),
        ),
    ];
    if let Some(script) = input.script {
        tags.extend([string(1024, script), string(1086, "/bin/sh")]); // POSTIN, POSTINPROG
    }
    if files.manifest {
        let names = members
            .iter()
            .map(|member| member.path.replacen("./", "/", 1))
            .collect();
        tags.push(HeaderEntry::new(1027, IndexData::StringArray(names))); // OLDFILENAMES
    }
    if let Some(digests) = files.digests {
        let digests = digests.iter().map(|digest| (*digest).to_owned()).collect();
        tags.push(HeaderEntry::new(1035, IndexData::StringArray(digests))); // FILEDIGESTS
    }
    if let Some(algorithm) = files.algorithm {
        tags.push(HeaderEntry::new(5011, IndexData::Int32(vec![algorithm]))); // FILEDIGESTALGO
    }
    let mut metadata = PackageMetadata {
        lead: Lead::new(&format!("{name}-1-1")),
        signature: Header::new_empty(),
        header: Header::from_entries(tags, IndexTag::RPMTAG_HEADERIMMUTABLE),
    };
    let header_digest = hex::encode(Sha256::digest(
        metadata.header_bytes().expect("encode fixture RPM header"),
    ));
    metadata.signature = Header::from_entries(
        [string(
            IndexSignatureTag::RPMSIGTAG_SHA256.into(),
            &header_digest,
        )],
        IndexSignatureTag::HEADER_SIGNATURES,
    );
    let mut bytes = Vec::new();
    metadata
        .write(&mut bytes)
        .expect("write fixture RPM metadata");
    bytes.extend_from_slice(&gzip(&payload, input.mtime));
    bytes
}

#[derive(Clone, Copy)]
struct CpioMember<'a> {
    path: &'a str,
    inode: u32,
    mode: u32,
    nlink: u32,
    bytes: &'a [u8],
}

impl<'a> CpioMember<'a> {
    fn regular(path: &'a str, bytes: &'a [u8]) -> Self {
        Self {
            path,
            inode: 1,
            mode: 0o100_644,
            nlink: 1,
            bytes,
        }
    }
}

fn cpio(archive: &mut Vec<u8>, member: CpioMember<'_>) {
    archive.extend_from_slice(b"070701");
    for field in [
        member.inode,
        member.mode,
        0, // uid
        0, // gid
        member.nlink,
        0, // mtime
        u32::try_from(member.bytes.len()).expect("fixture member fits newc"),
        0, // dev major
        0, // dev minor
        0, // rdev major
        0, // rdev minor
        u32::try_from(member.path.len() + 1).expect("fixture path fits newc"),
        0, // checksum (newc)
    ] {
        write!(archive, "{field:08x}").expect("write fixture newc header");
    }
    archive.extend_from_slice(member.path.as_bytes());
    archive.push(0);
    archive.resize(archive.len().next_multiple_of(4), 0);
    archive.extend_from_slice(member.bytes);
    archive.resize(archive.len().next_multiple_of(4), 0);
}

fn expect(bytes: &[u8], class: &str, reason: &str) {
    single(Format::Rpm, bytes, bytes, Value::Null, class, reason);
}

#[test]
fn rpm_file_digests_bind_regular_contents() {
    let contents = b"payload";
    let members = [
        CpioMember::regular("./usr/bin/file", contents),
        CpioMember::regular("./usr/bin/empty", b""),
        CpioMember {
            mode: 0o120_777,
            ..CpioMember::regular("./usr/bin/symlink", b"/outside/not-read")
        },
    ];
    let build = |algorithm, digests: Option<&[&str]>| {
        package_from_members(
            MAIN_NAME,
            BASE,
            &members,
            FileTags {
                manifest: true,
                digests,
                algorithm,
            },
        )
    };
    let md5 = hex::encode(Md5::digest(contents));
    let empty_md5 = hex::encode(Md5::digest(b""));
    let sha256 = hex::encode(Sha256::digest(contents));
    let empty_sha256 = hex::encode(Sha256::digest(b""));
    let sha512 = hex::encode(Sha512::digest(contents));
    let empty_sha512 = hex::encode(Sha512::digest(b""));
    for (algorithm, digest, empty) in [
        (None, md5.as_str(), empty_md5.as_str()),
        (Some(8), sha256.as_str(), empty_sha256.as_str()),
        (Some(10), sha512.as_str(), empty_sha512.as_str()),
    ] {
        expect(
            &build(algorithm, Some(&[digest, empty, ""])),
            "Exact",
            "exact",
        );
    }
    for digests in [
        None,
        Some([sha256.as_str(), empty_sha256.as_str()].as_slice()),
        Some(["", empty_sha256.as_str(), ""].as_slice()),
        Some([empty_sha256.as_str(), empty_sha256.as_str(), ""].as_slice()),
        Some([sha256.as_str(), empty_sha256.as_str(), sha256.as_str()].as_slice()),
    ] {
        expect(&build(Some(8), digests), "Unknown", "binding_mismatch");
    }
    expect(
        &build(Some(255), Some(&[&sha256, &empty_sha256, ""])),
        "Unknown",
        "unsupported",
    );

    let algorithm_only = FileTags {
        algorithm: Some(8),
        ..FileTags::default()
    };
    expect(
        &package_from_members(MAIN_NAME, BASE, &members, algorithm_only),
        "Unknown",
        "binding_mismatch",
    );
    expect(
        &package_from_members(
            MAIN_NAME,
            BASE,
            &[],
            FileTags {
                algorithm: Some(8),
                ..FileTags::default()
            },
        ),
        "Exact",
        "exact",
    );
}

#[test]
fn rpm_hardlink_digests_bind_all_names_to_the_shared_contents() {
    // Larger than the parser's member buffer: the carrier must be hashed in full.
    let contents = [b'x'; 8193];
    let carrier = CpioMember {
        nlink: 2,
        ..CpioMember::regular("./usr/bin/file", &contents)
    };
    let alias = CpioMember {
        nlink: 2,
        ..CpioMember::regular("./usr/bin/alias", b"")
    };
    let empty = CpioMember {
        bytes: b"",
        ..carrier
    };
    let build = |members: &[CpioMember<'_>], digests: &[&str]| {
        package_from_members(
            MAIN_NAME,
            BASE,
            members,
            FileTags {
                manifest: true,
                digests: Some(digests),
                algorithm: Some(8),
            },
        )
    };
    let hash = hex::encode(Sha256::digest(carrier.bytes));
    let empty_hash = hex::encode(Sha256::digest(b""));
    let hash = hash.as_str();
    let empty_hash = empty_hash.as_str();
    for members in [[alias, carrier], [carrier, alias]] {
        expect(&build(&members, &[hash, hash]), "Exact", "exact");
        for digests in [[hash, empty_hash], [empty_hash, hash], [empty_hash; 2]] {
            expect(&build(&members, &digests), "Unknown", "binding_mismatch");
        }
    }
    expect(&build(&[alias, empty], &[empty_hash; 2]), "Exact", "exact");
    expect(
        &build(&[alias, empty], &[hash; 2]),
        "Unknown",
        "binding_mismatch",
    );
}

#[test]
fn rpm_cpio_requires_directory_ancestors_in_both_orders() {
    let child = CpioMember::regular("./usr/bin/tool", b"tool");
    let parent = CpioMember::regular("./usr/bin", b"not a directory");
    // A neighboring prefix is not an ancestor and sorts before `usr/bin/`.
    let neighbor = CpioMember::regular("./usr/bin-extra", b"neighbor");
    let symlink = CpioMember {
        mode: 0o120_777,
        bytes: b"/outside/not-read",
        ..parent
    };
    let directory = CpioMember {
        mode: 0o040_755,
        bytes: b"",
        ..parent
    };
    for manifest in [false, true] {
        for (ancestor, class, reason) in [
            (parent, "Unknown", "malformed"),
            (symlink, "Unknown", "malformed"),
            (directory, "Exact", "exact"),
        ] {
            for members in [[ancestor, neighbor, child], [child, neighbor, ancestor]] {
                let bytes = package_from_members(
                    MAIN_NAME,
                    BASE,
                    &members,
                    FileTags {
                        manifest,
                        ..FileTags::default()
                    },
                );
                expect(&bytes, class, reason);
            }
        }
    }
    let path = "a".repeat(4096);
    let bytes = package_from_members(
        MAIN_NAME,
        BASE,
        &[CpioMember::regular(&path, b"")],
        FileTags::default(),
    );
    expect(&bytes, "Unknown", "limit_path");
}
