// SPDX-License-Identifier: Apache-2.0

use std::{fmt, process::Command};

use ubs_proto::builder::v1::{BuildSpec, RecipeFormat};

use super::GUEST_WORKDIR;
use crate::core::TrustedProfile;

fn epoch(spec: &BuildSpec) -> Option<u64> {
    spec.options.as_ref()?.buildtime.filter(|&time| time != 0)
}

/// Return whether UBS supplied an epoch. A missing value is the tool's
/// decision, not a signal to derive a time from a staged file or the clock.
pub(super) fn apply_epoch(command: &mut Command, spec: &BuildSpec) -> bool {
    if let Some(epoch) = epoch(spec) {
        command.env("SOURCE_DATE_EPOCH", epoch.to_string());
        true
    } else {
        false
    }
}

pub(super) fn evidence(spec: &BuildSpec, profile: &TrustedProfile) -> String {
    let (format, tool) = match spec.format() {
        RecipeFormat::Rpm => ("rpm", "rpmbuild"),
        RecipeFormat::Debian => ("debian", "dpkg-buildpackage"),
        RecipeFormat::Arch => ("arch", "makepkg"),
        RecipeFormat::Alpine => ("alpine", "abuild"),
        _ => unreachable!("validated recipe format"),
    };
    let time = epoch(spec);
    let source = if time.is_some() {
        "explicit"
    } else {
        "missing"
    };
    let epoch = |f: &mut fmt::Formatter<'_>| match time {
        Some(time) => write!(f, "{time}"),
        None => f.write_str("missing"),
    };
    // The bootstrap digest is an input identity, not an observed compiler
    // version. Do not log command arguments, dependency URLs or host paths.
    format!(
        "reproducibility policy=1 format={format} epoch={} source={source} \
         guest_workdir={GUEST_WORKDIR} path_mapping=disabled \
         optional_policy=native-defaults reason=no-verified-rebuild-invalidation \
         tool={tool} profile={:?} bootstrap_sha256={}\n",
        fmt::from_fn(epoch),
        profile.id,
        hex::encode(profile.bootstrap_sha256)
    )
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, process::Command};

    use ubs_proto::builder::v1::{BuildOptions, BuildSpec, IsolationClass, RecipeFormat};

    use super::{apply_epoch, evidence};
    use crate::core::TrustedProfile;

    #[test]
    fn epoch_evidence_matches_injection_without_disclosing_build_inputs() {
        let profile = TrustedProfile {
            id: "fixture".into(),
            bootstrap_id: "fixture".into(),
            bootstrap_sha256: [1; 32],
            isolation: IsolationClass::Container,
            architecture: "x86_64".into(),
        };
        for (format, tool) in [
            (RecipeFormat::Rpm, "rpmbuild"),
            (RecipeFormat::Debian, "dpkg-buildpackage"),
            (RecipeFormat::Arch, "makepkg"),
            (RecipeFormat::Alpine, "abuild"),
        ] {
            for (buildtime, expected, source) in [
                (None, None, "missing"),
                (Some(0), None, "missing"),
                (Some(1_735_689_600), Some("1735689600"), "explicit"),
            ] {
                let spec = BuildSpec {
                    format: format.into(),
                    recipe: "not-for-logs".into(),
                    options: Some(BuildOptions {
                        buildtime,
                        reason: Some("not-for-logs".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let mut command = Command::new(tool);
                assert_eq!(apply_epoch(&mut command, &spec), expected.is_some());
                let epoch = command
                    .get_envs()
                    .find(|(key, _)| *key == "SOURCE_DATE_EPOCH")
                    .and_then(|(_, value)| value);
                assert_eq!(epoch, expected.map(OsStr::new));
                let log = evidence(&spec, &profile);
                assert!(log.contains(&format!(
                    "epoch={} source={source}",
                    expected.unwrap_or("missing")
                )));
                assert!(log.contains(&format!("tool={tool}")));
                assert!(!log.contains("not-for-logs"));
            }
        }
    }
}
