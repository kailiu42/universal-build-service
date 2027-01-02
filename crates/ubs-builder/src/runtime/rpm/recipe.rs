// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context as _, Result, ensure};
use ubs_proto::builder::v1::BuildSpec;

use crate::runtime::{GUEST_WORKDIR, reproducibility};

const MAX_SPEC_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum BuildMode {
    Build,
    Repackage,
}

impl BuildMode {
    pub(super) fn arg(self) -> &'static str {
        match self {
            Self::Build => "-ba",
            Self::Repackage => "-bb",
        }
    }
}

pub(super) fn rpmbuild_argv(
    command: &mut Command,
    spec: &BuildSpec,
    jobs: u32,
    recipe: &str,
    mode: BuildMode,
) -> bool {
    command.args([mode.arg(), "--target", &spec.target_arch]);
    command.env("RPM_BUILD_NCPUS", jobs.to_string());
    let debug = matches!(mode, BuildMode::Build)
        && spec.options.as_ref().and_then(|options| options.debug) == Some(true);
    if let Some(options) = &spec.options {
        for definition in &options.macros {
            // RPM's --undefine pops one definition. Do not stack a project
            // definition on top of the distributor's when turning this off.
            if !debug && definition.name == "_enable_debug_packages" {
                continue;
            }
            define(command, &definition.name, &definition.value);
        }
        if let Some(disturl) = &options.disturl {
            define(command, "disturl", &disturl.replace('%', "%%"));
        }
    }
    if debug {
        define(command, "_build_create_debug", "1");
    } else {
        // RPM distributions can inject debug subpackages through either macro.
        command.args(["--undefine", "_enable_debug_packages"]);
        define(command, "debug_package", "%{nil}");
    }
    if reproducibility::apply_epoch(command, spec) {
        define(command, "_source_date_epoch_from_changelog", "0");
        define(command, "use_source_date_epoch_as_buildtime", "1");
        define(command, "_buildhost", "ubs.invalid");
    }
    define(command, "_topdir", GUEST_WORKDIR);
    define(command, "_sourcedir", "/ubs-build/SOURCES");
    define(command, "_rpmdir", "/ubs-build/RPMS");
    define(command, "_srcrpmdir", "/ubs-build/SRPMS");
    define(command, "_disable_source_fetch", "1");
    define(command, "_srcdefattr", "(-,root,root)");
    define(command, "_smp_build_ncpus", &jobs.to_string());
    define(command, "jobs", &jobs.to_string());
    define(command, "_smp_mflags", &format!("-j{jobs}"));
    if matches!(mode, BuildMode::Repackage) {
        define(command, "_buildshell", "/bin/bash");
        // Use the PIN created by the upstream recipe for its own NSS database
        // on detached imports instead of prompting on a TTY.
        command.env(
            "BASH_FUNC_pesign%%",
            r#"() { local arg; for arg; do
    if [[ $arg == -R ]]; then
        /usr/bin/pesign --pinfile "$PWD/nss-db/passwd" "$@"
        return
    fi
done
/usr/bin/pesign "$@"
}"#,
        );
    }
    let suppress_checks =
        spec.checks.as_ref().and_then(|checks| checks.recipe_checks) == Some(false);
    if suppress_checks {
        command.arg("--nocheck");
    }
    command.arg(recipe);
    suppress_checks
}

fn define(command: &mut Command, name: &str, value: &str) {
    command.arg("--define").arg(format!("{name} {value}"));
}

pub(super) fn prepare(spec: &BuildSpec, recipe: &Path, changelog: Option<&[u8]>) -> Result<()> {
    let target = spec.target.as_ref().context("build target not specified")?;
    let options = spec.options.as_ref();
    let release = options.and_then(|options| options.release.as_deref());
    let vcs = options.and_then(|options| options.vcs.as_deref());
    ensure!(
        [
            release,
            vcs,
            Some(target.package.as_str()),
            target.flavor.as_deref()
        ]
        .into_iter()
        .flatten()
        .all(|field| !field.contains(['\n', '\r', '\0'])),
        "invalid RPM recipe substitution value"
    );
    let mut content = Vec::new();
    File::open(recipe)?
        .take(MAX_SPEC_BYTES + 1)
        .read_to_end(&mut content)?;
    ensure!(
        content.len() as u64 <= MAX_SPEC_BYTES,
        "RPM recipe exceeds size limit"
    );
    let transformed = rewrite(
        &content,
        &target.package,
        target.flavor.as_deref().unwrap_or_default(),
        release,
        vcs,
        changelog,
    );
    if transformed != content {
        let mut file = OpenOptions::new().write(true).truncate(true).open(recipe)?;
        file.write_all(&transformed)?;
    }
    Ok(())
}

fn rewrite(
    input: &[u8],
    package: &str,
    flavor: &str,
    release: Option<&str>,
    vcs: Option<&str>,
    changelog: Option<&[u8]>,
) -> Vec<u8> {
    let mut result = Vec::with_capacity(input.len());
    let mut preamble = true;
    let mut in_changelog = false;
    let mut name_seen = false;
    for line in input.split_inclusive(|&byte| byte == b'\n') {
        let line = replace_bytes(Cow::Borrowed(line), b"@BUILD_FLAVOR@", flavor.as_bytes());
        let line = replace_bytes(line, b"@OBS_PACKAGE@", package.as_bytes());
        let directive = line
            .trim_ascii_start()
            .split(u8::is_ascii_whitespace)
            .next()
            .unwrap_or_default();
        if matches!(
            directive,
            b"%description"
                | b"%prep"
                | b"%generate_buildrequires"
                | b"%conf"
                | b"%build"
                | b"%install"
                | b"%check"
                | b"%clean"
                | b"%files"
                | b"%changelog"
                | b"%pre"
                | b"%post"
                | b"%preun"
                | b"%postun"
                | b"%pretrans"
                | b"%posttrans"
        ) {
            preamble = false;
            in_changelog = directive == b"%changelog";
        } else if directive == b"%package" {
            preamble = true;
            in_changelog = false;
        }
        if in_changelog && changelog.is_some() {
            continue;
        }
        if preamble && let Some(colon) = line.iter().position(|&byte| byte == b':') {
            let field = line[..colon].trim_ascii();
            if let Some(vcs) = vcs {
                if field.eq_ignore_ascii_case(b"vcs") {
                    continue;
                }
                if !name_seen && field.eq_ignore_ascii_case(b"name") {
                    name_seen = true;
                    result.extend_from_slice(&line);
                    if !line.ends_with(b"\n") {
                        result.push(b'\n');
                    }
                    result.extend_from_slice(b"VCS: ");
                    result.extend_from_slice(vcs.replace('%', "%%").as_bytes());
                    result.push(b'\n');
                    continue;
                }
            }
            if field.eq_ignore_ascii_case(b"release")
                && let Some(new_value) = release_value(line[colon + 1..].trim_ascii(), release)
            {
                result.extend_from_slice(b"Release: ");
                result.extend_from_slice(&new_value);
                result.push(b'\n');
                continue;
            }
        }
        result.extend_from_slice(&line);
    }
    if let Some(changelog) = changelog {
        if !result.ends_with(b"\n") {
            result.push(b'\n');
        }
        result.extend_from_slice(b"\n%changelog\n");
        result.extend_from_slice(changelog);
    }
    result
}

fn split_bytes<'a>(input: &'a [u8], needle: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let start = input
        .windows(needle.len())
        .position(|part| part == needle)?;
    Some((&input[..start], &input[start + needle.len()..]))
}

fn replace_bytes<'a>(input: Cow<'a, [u8]>, needle: &[u8], replacement: &[u8]) -> Cow<'a, [u8]> {
    let Some((mut prefix, mut rest)) = split_bytes(&input, needle) else {
        return input;
    };
    let mut output = Vec::with_capacity(input.len());
    loop {
        output.extend_from_slice(prefix);
        output.extend_from_slice(replacement);
        let Some((next_prefix, next_rest)) = split_bytes(rest, needle) else {
            break;
        };
        prefix = next_prefix;
        rest = next_rest;
    }
    output.extend_from_slice(rest);
    Cow::Owned(output)
}

fn release_value<'a>(original: &'a [u8], release: Option<&'a str>) -> Option<Cow<'a, [u8]>> {
    const RELEASE: &[u8] = b"<RELEASE";
    const CI: &[u8] = b"<CI_CNT>";
    const BUILD: &[u8] = b"<B_CNT>";

    let value = if let Some((mut prefix, mut after)) = split_bytes(original, RELEASE) {
        let mut value = Vec::with_capacity(original.len());
        loop {
            value.extend_from_slice(prefix);
            let digits = after
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if let Some(rest) = after[digits..].strip_prefix(b">") {
                value.extend_from_slice(release.unwrap_or("0").as_bytes());
                after = rest;
            } else {
                value.extend_from_slice(RELEASE);
            }
            let Some((next_prefix, next_after)) = split_bytes(after, RELEASE) else {
                break;
            };
            prefix = next_prefix;
            after = next_after;
        }
        value.extend_from_slice(after);
        Cow::Owned(value)
    } else {
        Cow::Borrowed(original)
    };

    let has_ci = split_bytes(&value, CI).is_some();
    if has_ci || split_bytes(&value, BUILD).is_some() {
        let (ci, build) = release.map_or(("0", "0"), |release| {
            release.rsplit_once('.').unwrap_or(if has_ci {
                (release, "0")
            } else {
                ("0", release)
            })
        });
        let value = replace_bytes(value, CI, ci.as_bytes());
        return Some(replace_bytes(value, BUILD, build.as_bytes()));
    }
    match value {
        Cow::Owned(_) => Some(value),
        Cow::Borrowed(_) => release.map(|release| {
            replace_bytes(Cow::Borrowed(release.as_bytes()), b"<SPEC_REL>", original)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use ubs_proto::builder::v1::{BuildOptions, BuildTarget, CheckPolicy, MacroDefinition};

    #[test]
    fn debug_package_policy_follows_project_macros() {
        for (mode, mode_arg) in [(BuildMode::Build, "-ba"), (BuildMode::Repackage, "-bb")] {
            for debug in [None, Some(None), Some(Some(false)), Some(Some(true))] {
                let spec = BuildSpec {
                    target_arch: "x86_64".into(),
                    options: debug.map(|debug| BuildOptions {
                        debug,
                        macros: [
                            ("_build_create_debug", "0"),
                            ("_enable_debug_packages", "1"),
                            ("debug_package", "project"),
                        ]
                        .into_iter()
                        .map(|(name, value)| MacroDefinition {
                            name: name.into(),
                            value: value.into(),
                        })
                        .collect(),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let mut command = Command::new("rpmbuild");
                rpmbuild_argv(&mut command, &spec, 2, "debug.spec", mode);
                assert_eq!(command.get_args().next(), Some(OsStr::new(mode_arg)));
                let args: Vec<_> = command.get_args().collect();
                let policy: Vec<_> = args
                    .windows(2)
                    .filter_map(|pair| {
                        let value = pair[1].to_str()?;
                        matches!(
                            value.split_whitespace().next(),
                            Some(
                                "_build_create_debug" | "_enable_debug_packages" | "debug_package"
                            )
                        )
                        .then_some((pair[0], value))
                    })
                    .collect();

                let enabled = mode_arg == "-ba" && debug == Some(Some(true));
                let define = OsStr::new("--define");
                let mut expected = Vec::new();
                if debug.is_some() {
                    expected.push((define, "_build_create_debug 0"));
                    if enabled {
                        expected.push((define, "_enable_debug_packages 1"));
                    }
                    expected.push((define, "debug_package project"));
                }
                if enabled {
                    expected.push((define, "_build_create_debug 1"));
                } else {
                    expected.push((OsStr::new("--undefine"), "_enable_debug_packages"));
                    expected.push((define, "debug_package %{nil}"));
                }
                assert_eq!(policy, expected, "{mode_arg}: {debug:?}");
            }
        }
    }

    #[test]
    fn disabling_recipe_checks_only_adds_nocheck() {
        let mut spec = BuildSpec {
            target_arch: "x86_64".into(),
            options: Some(BuildOptions {
                macros: vec![MacroDefinition {
                    name: "_with_tests".into(),
                    value: "1".into(),
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut default = Command::new("rpmbuild");
        assert!(!rpmbuild_argv(
            &mut default,
            &spec,
            2,
            "checks.spec",
            BuildMode::Build
        ));
        let normal: Vec<_> = default.get_args().collect();
        assert!(normal.contains(&OsStr::new("_with_tests 1")));
        assert!(!normal.contains(&OsStr::new("--nocheck")));
        for recipe_checks in [None, Some(true), Some(false)] {
            spec.checks = Some(CheckPolicy {
                recipe_checks,
                ..Default::default()
            });
            let mut command = Command::new("rpmbuild");
            let suppress = recipe_checks == Some(false);
            assert_eq!(
                rpmbuild_argv(&mut command, &spec, 2, "checks.spec", BuildMode::Build),
                suppress
            );
            let mut expected = normal.clone();
            if suppress {
                expected.insert(expected.len() - 1, OsStr::new("--nocheck"));
            }
            assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn explicit_epoch_preserves_the_recipe_compiler_flags() {
        let spec = BuildSpec {
            target_arch: "x86_64".into(),
            options: Some(BuildOptions {
                buildtime: Some(1_735_689_600),
                macros: vec![MacroDefinition {
                    name: "optflags".into(),
                    value: "-O1 -g -ffile-prefix-map=/ubs-build=/chosen".into(),
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut command = Command::new("rpmbuild");
        rpmbuild_argv(&mut command, &spec, 2, "flags.spec", BuildMode::Build);
        let mut optflags = command
            .get_args()
            .filter(|arg| arg.to_str().is_some_and(|arg| arg.starts_with("optflags ")));
        assert_eq!(
            optflags.next(),
            Some(OsStr::new(
                "optflags -O1 -g -ffile-prefix-map=/ubs-build=/chosen"
            ))
        );
        assert_eq!(optflags.next(), None);
        assert!(
            command
                .get_args()
                .any(|arg| arg == "use_source_date_epoch_as_buildtime 1")
        );
    }

    #[test]
    fn replaces_release_tags_but_not_shell_content() {
        let input = b"Name: @OBS_PACKAGE@\nRelease: 1.<RELEASE42>\n%description\n@BUILD_FLAVOR@\n%build\nRelease: keep\n";
        let output = rewrite(input, "my-pkg", "debug", Some("4"), None, None);
        assert_eq!(
            output,
            b"Name: my-pkg\nRelease: 1.4\n%description\ndebug\n%build\nRelease: keep\n"
        );
    }

    #[test]
    fn prepare_preserves_latin1_spec() -> Result<()> {
        let recipe = tempfile::NamedTempFile::new()?;
        std::fs::write(
            recipe.path(),
            b"vCs: old\nnAmE: @OBS_PACKAGE@\r\nVCS: duplicate\nrElEaSe: 1.<RELEASE>\n\
              %description\r\ncaf\xe9 @BUILD_FLAVOR@\r\n%changelog\n- caf\xe9",
        )?;
        let spec = BuildSpec {
            target: Some(BuildTarget {
                package: "coffee".into(),
                flavor: Some("@OBS_PACKAGE@-debug".into()),
                ..Default::default()
            }),
            options: Some(BuildOptions {
                release: Some("4".into()),
                vcs: Some("repo%rev".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        prepare(&spec, recipe.path(), None)?;

        assert_eq!(
            std::fs::read(recipe.path())?,
            b"nAmE: coffee\r\nVCS: repo%%rev\nRelease: 1.4\n\
              %description\r\ncaf\xe9 coffee-debug\r\n%changelog\n- caf\xe9"
        );
        Ok(())
    }

    #[test]
    fn replaces_changelog_without_dropping_later_sections() {
        let input = b"Release: caf\xe9\n%changelog\nold \xff\n%package extra\n\
                      Release: <CI_CNT>.<B_CNT>\n%build\nRelease: keep \xe9";
        let output = rewrite(
            input,
            "",
            "",
            Some("4.2.<SPEC_REL>"),
            None,
            Some(b"new \xe9"),
        );
        assert_eq!(
            output,
            b"Release: 4.2.caf\xe9\n%package extra\nRelease: 4.2.<SPEC_REL>\n\
              %build\nRelease: keep \xe9\n\n%changelog\nnew \xe9"
        );
    }

    #[test]
    fn release_count_defaults_preserve_non_utf8_bytes() {
        let input = b"Release: \xe9<CI_CNT>.<B_CNT>.<RELEASE42>\n";
        assert_eq!(
            rewrite(input, "", "", None, None, None),
            b"Release: \xe90.0.0\n"
        );
        assert_eq!(
            rewrite(input, "", "", Some("7"), None, None),
            b"Release: \xe97.0.7\n"
        );
        assert_eq!(
            rewrite(b"Release: \xe9<B_CNT>", "", "", Some("7"), None, None),
            b"Release: \xe97\n"
        );
    }

    #[test]
    fn prepare_rejects_invalid_substitutions_and_oversized_recipes() -> Result<()> {
        let recipe = tempfile::NamedTempFile::new()?;
        let original = b"Name: @OBS_PACKAGE@\n";
        std::fs::write(recipe.path(), original)?;
        let mut spec = BuildSpec {
            target: Some(BuildTarget {
                package: "coffee".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        for release in ["1\n2", "1\r2", "1\x002"] {
            spec.options = Some(BuildOptions {
                release: Some(release.into()),
                ..Default::default()
            });
            let error = prepare(&spec, recipe.path(), None).unwrap_err();
            assert_eq!(error.to_string(), "invalid RPM recipe substitution value");
            assert_eq!(std::fs::read(recipe.path())?, original);
        }

        spec.options = None;
        recipe.as_file().set_len(MAX_SPEC_BYTES + 1)?;
        let error = prepare(&spec, recipe.path(), None).unwrap_err();
        assert_eq!(error.to_string(), "RPM recipe exceeds size limit");
        Ok(())
    }
}
