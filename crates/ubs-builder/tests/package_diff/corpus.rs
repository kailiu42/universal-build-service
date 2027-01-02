// SPDX-License-Identifier: Apache-2.0

use std::{fs, io};

use flate2::bufread::GzDecoder;
use serde_json::Value;

use super::{Artifact, Comparison, Format};

#[path = "../../../../testdata/binary-corpus/corpus.rs"]
mod binary_corpus;

use binary_corpus::Sample;

fn read_package(sample: &Sample) -> Vec<u8> {
    fs::read(&sample.path).unwrap_or_else(|error| panic!("read {}: {error}", sample.path.display()))
}

fn compare(
    sample: &Sample,
    format: Format,
    left: &[u8],
    right: &[u8],
    class: &str,
    reason: &str,
) -> Value {
    let basename = sample
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("UTF-8 corpus package basename");
    let artifact = |bytes| Artifact {
        role: "main_package",
        name: basename.to_owned(),
        bytes,
        owner: None,
    };
    let stage = match format {
        Format::Apk => "signed",
        Format::Rpm
            if sample
                .features
                .split(',')
                .any(|feature| feature == "upstream-sig") =>
        {
            "signed"
        }
        _ => "build",
    };
    let arch = match sample.arch.as_str() {
        "all" | "any" | "noarch" => format.arch(),
        arch => arch,
    };
    eprintln!("{}: expect {class} ({reason})", sample.path.display());
    Comparison {
        format,
        stage,
        left: &[artifact(left)],
        right: &[artifact(right)],
        limits: Value::Null,
    }
    .expect_for_arch(arch, class, reason)
}

fn first_gzip_member_len(package: &[u8]) -> usize {
    // Use a single-member decoder over a BufRead to find the boundary.
    // Discard the expanded bytes: the original member will be moved unchanged.
    let mut remainder = package;
    io::copy(&mut GzDecoder::new(&mut remainder), &mut io::sink())
        .expect("decode first gzip member of the signed APK");
    package.len() - remainder.len()
}

fn compare_signed_apks(samples: &[Sample]) {
    let apks: Vec<_> = samples
        .iter()
        .filter(|sample| sample.format == "apk")
        .map(|sample| {
            let package = read_package(sample);
            let signature_end = first_gzip_member_len(&package);
            (sample, package, signature_end)
        })
        .collect();
    assert!(
        apks.len() >= 2,
        "need distinct signed APKs for member swaps"
    );

    for ((sample, original, signature_end), (_, donor, donor_signature_end)) in
        apks.iter().zip(apks.iter().cycle().skip(1))
    {
        let exact = compare(sample, Format::Apk, original, original, "Exact", "exact");
        assert_eq!(exact["left"], exact["right"], "{exact}");

        let (signature, rest) = original.split_at(*signature_end);
        let donor_signature = &donor[..*donor_signature_end];
        assert_ne!(signature, donor_signature, "need a distinct donor member");
        assert!(!rest.is_empty(), "signed APK must have further members");
        let mut variant =
            Vec::with_capacity(original.len().max(donor_signature.len() + rest.len()));
        variant.extend_from_slice(original);
        assert_eq!(variant[3] & 2, 0, "outer gzip header has a CRC");
        variant[4] ^= 1;
        let timestamp = compare(
            sample,
            Format::Apk,
            original,
            &variant,
            "ContainerOnly",
            "gzip_mtime",
        );
        assert_ne!(
            timestamp["left"]["original"],
            timestamp["right"]["original"]
        );
        for field in ["container", "metadata", "tree"] {
            assert_eq!(timestamp["left"][field], timestamp["right"][field]);
        }

        // Only the opaque first member changes. The original compressed control
        // and data members are copied verbatim, preserving their binding.
        variant.clear();
        variant.extend_from_slice(donor_signature);
        variant.extend_from_slice(rest);
        let swapped = compare(
            sample,
            Format::Apk,
            original,
            &variant,
            "Changed",
            "signature_changed",
        );
        for field in ["metadata", "tree"] {
            assert_eq!(swapped["left"][field], swapped["right"][field]);
        }

        compare(
            sample,
            Format::Apk,
            original,
            &original[..original.len() - 1],
            "Unknown",
            "truncated",
        );
    }

    let apk = |name| {
        let (sample, package, _) = apks
            .iter()
            .find(|(sample, _, _)| sample.name == name)
            .unwrap_or_else(|| panic!("missing curated APK {name}"));
        (*sample, package.as_slice())
    };
    let (sample, zstd) = apk("zstd");
    let (_, libs) = apk("zstd-libs");
    // Hold the inventory slot fixed: the identity comes from the package bytes.
    compare(
        sample,
        Format::Apk,
        zstd,
        libs,
        "Changed",
        "identity_changed",
    );
}

#[test]
#[ignore = "requires the local binary corpus and sha256sum"]
fn corpus_package_diff_real_packages() {
    let samples = binary_corpus::samples().expect("load the pinned binary corpus");
    compare_signed_apks(&samples);
    for sample in &samples {
        let format = match sample.format.as_str() {
            "rpm" => Format::Rpm,
            "deb" => Format::Deb,
            "arch" => Format::Arch,
            // Kernel modules have no native package role. The Arch detached
            // signature is not a package or a row in the binary manifest.
            "apk" | "module" => continue,
            format => panic!("unexpected corpus format {format}"),
        };
        let package = read_package(sample);
        let exact = compare(sample, format, &package, &package, "Exact", "exact");
        assert_eq!(exact["left"], exact["right"], "{exact}");
    }
}
