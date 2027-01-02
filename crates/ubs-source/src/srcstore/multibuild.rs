//! Validation of the base source manifest before publication.

use std::collections::HashSet;

use axum::http::StatusCode;
use ubs_db::source::revisions::TreeEntry;
use ubs_model::{
    types::{MultibuildName, PackageName},
    xml::{self, Multibuild},
};
use ubs_storage_client::server::response::ApiError;

use super::{SrcstoreState, expand};

pub(super) const FILE_NAME: &str = "_multibuild";
pub(super) const MAX_BYTES: usize = 1024 * 1024;

/// Validates an authored manifest without normalizing its bytes or flavor order.
pub(super) fn validate_manifest(package: &PackageName, bytes: &[u8]) -> Result<(), ApiError> {
    names(package, bytes, |_| {}).map(|_| ())
}

fn names(
    package: &PackageName,
    bytes: &[u8],
    mut flavor_name: impl FnMut(MultibuildName),
) -> Result<bool, ApiError> {
    if bytes.len() > MAX_BYTES {
        return Err(invalid(
            "_multibuild exceeds the source manifest size limit",
        ));
    }
    let text = str::from_utf8(bytes).map_err(|_| invalid("_multibuild must be UTF-8"))?;
    let manifest: Multibuild =
        xml::from_str_strict(text).map_err(|_| invalid("Invalid _multibuild XML"))?;
    if !matches!(
        manifest.build_empty.as_deref(),
        None | Some("true" | "false" | "1" | "0")
    ) {
        return Err(invalid("_multibuild buildemptyflavor must be a boolean"));
    }
    if !manifest.flavors.is_empty() && !manifest.packages.is_empty() {
        return Err(invalid(
            "_multibuild cannot contain both flavor and package elements",
        ));
    }
    // Duplicate declarations are valid; the scheduler deduplicates them in order.
    for flavor in manifest.flavors.into_iter().chain(manifest.packages) {
        flavor_name(
            MultibuildName::try_from(format!("{package}:{flavor}"))
                .map_err(|_| invalid("Invalid _multibuild flavor name"))?,
        );
    }
    Ok(!matches!(
        manifest.build_empty.as_deref(),
        Some("false" | "0")
    ))
}

/// Returns the base and flavor producers declared by the effective source manifest.
pub(super) async fn producers(
    state: &SrcstoreState,
    snapshot: &super::snapshot::Snapshot,
) -> Result<Vec<MultibuildName>, ApiError> {
    let mut plain = None;
    let mut generated: Option<&TreeEntry> = None;
    let mut has_service = snapshot.has_service;
    for entry in &snapshot.entries {
        match entry.name() {
            "_service" => has_service = true,
            FILE_NAME => plain = Some(entry),
            name if name
                .strip_prefix("_service:")
                .is_some_and(|tail| tail.ends_with(":_multibuild"))
                && generated.is_none_or(|previous| previous.name() < name) =>
            {
                generated = Some(entry);
            }
            _ => {}
        }
    }
    let entry = if has_service {
        generated.or(plain)
    } else {
        plain
    };
    let mut producers = Vec::new();
    let include_base = if let Some(entry) = entry {
        let bytes = snapshot.read_blob(state, entry, MAX_BYTES).await?;
        let mut seen = HashSet::new();
        match bytes.as_deref().map(|bytes| {
            names(&snapshot.package, bytes, |name| {
                if seen.insert(name.clone()) {
                    producers.push(name);
                }
            })
        }) {
            Some(Ok(include)) => include,
            // The scheduler ignores an invalid manifest as a whole.
            _ => {
                producers.clear();
                true
            }
        }
    } else {
        true
    };
    if include_base {
        let base = MultibuildName::try_from(snapshot.package.as_str())
            .map_err(|_| invalid("Invalid _multibuild base package name"))?;
        producers.insert(0, base);
    }
    Ok(producers)
}

/// Validates the immutable base manifest, if present, under its registered checksum.
pub(super) async fn validate_tree(
    state: &SrcstoreState,
    package: &PackageName,
    entries: &[TreeEntry],
) -> Result<(), ApiError> {
    let Some(entry) = entries.iter().find(|entry| entry.name() == FILE_NAME) else {
        return Ok(());
    };
    let bytes = expand::read_plan_blob(state, package, entry, MAX_BYTES as u64)
        .await?
        .ok_or_else(|| invalid("_multibuild exceeds the source manifest size limit"))?;
    validate_manifest(package, &bytes)
}

fn invalid(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "validation_failed", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_tests_selects_upstream_multibuild_flavors() {
        let fixtures = crate::corpus_tests::files(|name| name == FILE_NAME);
        assert!(
            fixtures.len() >= 4,
            "expected four upstream multibuild definitions"
        );
        let base = "base".parse().unwrap();
        for (path, _, bytes) in fixtures {
            let expected: Multibuild = quick_xml::de::from_reader(bytes.as_slice()).unwrap();
            let mut actual = Vec::new();
            let include_base = names(&base, &bytes, |name| actual.push(name))
                .unwrap_or_else(|error| panic!("{path}: {:?}", error.into_parts()));
            assert_eq!(
                actual.iter().map(|name| name.as_str()).collect::<Vec<_>>(),
                expected
                    .flavors
                    .iter()
                    .chain(&expected.packages)
                    .map(|flavor| format!("{base}:{flavor}"))
                    .collect::<Vec<_>>(),
                "{path}",
            );
            assert_eq!(
                include_base,
                expected
                    .build_empty
                    .as_deref()
                    .is_none_or(|value| matches!(value, "true" | "1")),
                "{path}",
            );
        }
    }

    #[test]
    fn real_xml_corpus_multibuild_validates_and_extracts_producers_in_order() {
        let base = "ImageMagick".parse().expect("valid package");
        let input = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ubs-model/tests/fixtures/real_xml_corpus/slfo-imagemagick-multibuild.xml"
        ));
        validate_manifest(&base, input).expect("valid OBS manifest");

        let mut flavors = Vec::new();
        assert!(names(&base, input, |name| flavors.push(name)).expect("valid OBS flavors"));
        assert_eq!(
            flavors
                .iter()
                .map(MultibuildName::as_str)
                .collect::<Vec<_>>(),
            [
                "ImageMagick:config_open",
                "ImageMagick:config_limited",
                "ImageMagick:config_secure",
                "ImageMagick:config_websafe",
            ]
        );
    }

    #[test]
    fn rejects_invalid_manifests_with_validation_failed() {
        let base = "pkg".parse().expect("valid package");
        for input in [
            b"<multibuild><flavor>a</flavor>".as_slice(),
            b"<multibuild><flavor>a</flavor><package>b</package></multibuild>",
            b"<multibuild><flavor></flavor></multibuild>",
            b"<multibuild buildemptyflavor=\"yes\"><flavor>a</flavor></multibuild>",
            b"<multibuild unknown=\"true\"><flavor>a</flavor></multibuild>",
            b"<multibuild><flavor>a</flavor><unknown/></multibuild>",
        ] {
            let (status, body) = validate_manifest(&base, input)
                .expect_err("invalid manifest")
                .into_parts();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body.error, "validation_failed");
        }
    }

    #[test]
    fn accepts_duplicate_flavors_and_explicit_empty_build_policy() {
        let base = "pkg".parse().expect("valid package");
        for input in [
            b"<multibuild buildemptyflavor=\"false\"><flavor>z</flavor><flavor>a</flavor><flavor>z</flavor></multibuild>".as_slice(),
            b"<multibuild buildemptyflavor=\"true\"><package>a</package></multibuild>",
        ] {
            validate_manifest(&base, input).expect("valid manifest");
        }
    }
}
