use std::{fmt::Write as _, fs};

use anyhow::{Context as _, Result};
use md5::{Digest as _, Md5};
use ubs_builder::core::validate;
use ubs_proto::builder::v1;

use super::{BuildPlan, NativeInputs, pack, profile, recipe_inputs, stage_source};
use crate::executor::native_inputs;

const BUDGET: u64 = 2 * 1024 * 1024;
const SLFO: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/staging/seed/slfo.prjconf"
));
const LEAP: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../deploy/staging/seed/prjconf"
));

macro_rules! corpus {
    ($file:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ubs-buildrecipe/tests/fixtures/real_corpus/",
            $file
        ))
    };
}

#[test]
#[ignore = "run in the path-filtered recipe corpus CI job"]
fn rpm_project_configs_preserve_source_packages_and_multibuild_targets() -> Result<()> {
    let cases = [
        Case {
            project: "SUSE:SLFO:1.2",
            package: "zlib",
            flavor: None,
            config: SLFO,
            format: v1::RecipeFormat::Rpm,
            recipe: ("zlib.spec", corpus!("spec/opensuse-zlib/input.spec")),
            companions: &[("baselibs.conf", corpus!("baselibs.conf"))],
            macro_fragment: Some(("default_firewall_backend", "nftables")),
            set_vcs: true,
        },
        Case {
            project: "openSUSE:Leap:16.0",
            package: "python313",
            flavor: Some("nogil-base"),
            config: LEAP,
            format: v1::RecipeFormat::Rpm,
            recipe: (
                "python313.spec",
                corpus!("spec/opensuse-python313-nogil-base/input.spec"),
            ),
            companions: &[("_multibuild", corpus!("_multibuild"))],
            macro_fragment: Some(("suse_build_hwcaps_libs", "\\\n#!BuildTarget: ")),
            set_vcs: true,
        },
        Case {
            project: "openEuler-24.03-LTS-SP4:everything",
            package: "zlib",
            flavor: None,
            config: std::str::from_utf8(corpus!("prjconf/openeuler-sp4/input.conf"))?,
            format: v1::RecipeFormat::Rpm,
            recipe: ("zlib.spec", corpus!("spec/openeuler-sp4-zlib/input.spec")),
            companions: &[],
            macro_fragment: Some(("dist", ".oe2403sp4")),
            set_vcs: false,
        },
        Case {
            project: "openSUSE:Leap:16.0",
            package: "wine",
            flavor: Some("staging"),
            config: LEAP,
            format: v1::RecipeFormat::Rpm,
            recipe: ("wine.spec", corpus!("spec/opensuse-leap16-wine/input.spec")),
            companions: &[(
                "_multibuild",
                corpus!("spec/opensuse-leap16-wine/_multibuild"),
            )],
            macro_fragment: Some(("suse_build_hwcaps_libs", "\\\n#!BuildTarget: ")),
            set_vcs: true,
        },
        Case {
            project: "SUSE:SLFO:1.2",
            package: "bash-completion",
            flavor: Some("doc"),
            config: SLFO,
            format: v1::RecipeFormat::Rpm,
            recipe: (
                "bash-completion.spec",
                corpus!("spec/suse-slfo12-bash-completion/input.spec"),
            ),
            companions: &[(
                "_multibuild",
                corpus!("spec/suse-slfo12-bash-completion/_multibuild"),
            )],
            macro_fragment: Some(("default_firewall_backend", "nftables")),
            set_vcs: true,
        },
        Case {
            project: "openEuler-24.03-LTS-SP4:everything",
            package: "glibc",
            flavor: None,
            config: std::str::from_utf8(corpus!("prjconf/openeuler-sp4/input.conf"))?,
            format: v1::RecipeFormat::Rpm,
            recipe: ("glibc.spec", corpus!("spec/openeuler-sp4-glibc/input.spec")),
            companions: &[],
            macro_fragment: Some(("dist", ".oe2403sp4")),
            set_vcs: false,
        },
    ];
    for case in &cases {
        pack_case(case).with_context(|| {
            format!("{} x86_64 {} {:?}", case.project, case.package, case.flavor)
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "run in the path-filtered recipe corpus CI job"]
fn non_rpm_recipes_pack_without_rpm_options() -> Result<()> {
    let cases = [
        Case {
            project: "Debian:12",
            package: "zlib",
            flavor: None,
            config: std::str::from_utf8(corpus!("prjconf/debian-12/input.conf"))?,
            format: v1::RecipeFormat::Debian,
            recipe: (
                "zlib_1.2.13.dfsg-1.dsc",
                corpus!("debian-dsc/bookworm-zlib/zlib_1.2.13.dfsg-1.dsc"),
            ),
            companions: &[],
            macro_fragment: None,
            set_vcs: false,
        },
        Case {
            project: "Arch:Core",
            package: "zlib",
            flavor: None,
            config: std::str::from_utf8(corpus!("prjconf/arch-core/input.conf"))?,
            format: v1::RecipeFormat::Arch,
            recipe: ("PKGBUILD", corpus!("arch/zlib-1.4/PKGBUILD")),
            companions: &[],
            macro_fragment: None,
            set_vcs: false,
        },
        Case {
            project: "Alpine",
            package: "curl",
            flavor: None,
            // The GPL OBS bridge is crate-only; the APKBUILD excerpt contains
            // the factual package metadata from Alpine's official aports.
            config: "Type: apk\nBinarytype: apk\n",
            format: v1::RecipeFormat::Alpine,
            recipe: ("APKBUILD", corpus!("alpine/curl/APKBUILD")),
            companions: &[],
            macro_fragment: None,
            set_vcs: false,
        },
    ];
    for case in &cases {
        pack_case(case).with_context(|| format!("{} x86_64 {}", case.project, case.package))?;
    }
    Ok(())
}

struct Case {
    project: &'static str,
    package: &'static str,
    flavor: Option<&'static str>,
    config: &'static str,
    format: v1::RecipeFormat,
    recipe: (&'static str, &'static [u8]),
    companions: &'static [(&'static str, &'static [u8])],
    macro_fragment: Option<(&'static str, &'static str)>,
    set_vcs: bool,
}

fn pack_case(case: &Case) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (name, bytes) = case.recipe;
    let (mut info, mut prepared) = recipe_inputs(root.path(), name, bytes)?;
    info.project = Some(case.project.parse()?);
    info.package = Some(match case.flavor {
        Some(flavor) => format!("{}:{flavor}", case.package).parse()?,
        None => case.package.parse()?,
    });
    info.config = Some(case.config.into());
    info.vcs = Some("git://example.test/source#pinned".into());
    if !case.companions.is_empty() {
        for &(name, bytes) in case.companions {
            prepared
                .sources
                .push(stage_source(root.path(), name, bytes)?);
        }
        prepared
            .sources
            .sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let mut listing = String::new();
        for source in &prepared.sources {
            writeln!(listing, "{}  {}", source.md5, source.name)?;
        }
        info.verifymd5 = Some(hex::encode(Md5::digest(listing)).parse()?);
    }

    let plan = BuildPlan::new(&info)?;
    native_inputs::validate(&plan, "x86_64", true)?;
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, BUDGET, BUDGET)?;
    let disk = fs::read(objects.path())?;
    let validated = validate(&start, "job-42-shadow", &profile(), disk.len() as u64)?;
    validated.verify_source_manifest()?;
    let spec = validated.spec();
    let target = spec.target.as_ref().context("missing build target")?;
    let options = spec.options.as_ref().context("missing build options")?;
    let inputs = spec.inputs.as_ref().context("missing build inputs")?;
    assert_eq!(spec.format(), case.format, "{name}");
    assert_eq!(validated.recipe(), name);
    assert_eq!(target.package, case.package, "{name}");
    assert_eq!(target.flavor.as_deref(), case.flavor, "{name}");
    assert_eq!(
        options.vcs.as_deref(),
        info.vcs.as_deref().filter(|_| case.set_vcs),
        "{name}"
    );
    if let Some((macro_name, fragment)) = case.macro_fragment {
        assert!(
            options
                .macros
                .iter()
                .any(|definition| definition.name == macro_name
                    && definition.value.contains(fragment)),
            "{name}: missing macro {macro_name} containing {fragment:?}"
        );
    }
    if case.format != v1::RecipeFormat::Rpm {
        assert!(options.macros.is_empty(), "{name}");
    }
    assert_eq!(
        options.baselibs,
        (case.format == v1::RecipeFormat::Rpm).then_some(true),
        "{name}"
    );

    let object_bytes = |id| -> Result<&[u8]> {
        let blob = inputs
            .objects
            .iter()
            .find(|blob| blob.id == id)
            .context("missing object")?;
        let offset = usize::try_from(blob.disk_offset)?;
        let size = usize::try_from(blob.size_bytes)?;
        Ok(&disk[offset..offset + size])
    };
    let packed_sources = &inputs.sources.as_ref().context("missing sources")?.entries;
    assert_eq!(packed_sources.len(), case.companions.len() + 1);
    for (name, expected) in std::iter::once(case.recipe).chain(case.companions.iter().copied()) {
        let source = packed_sources
            .iter()
            .find(|source| source.name == name)
            .with_context(|| format!("missing source {name}"))?;
        assert_eq!(object_bytes(source.object_id)?, expected, "{name}");
    }
    let config = inputs
        .expanded_config_object_id
        .context("missing expanded config")?;
    assert_eq!(object_bytes(config)?, case.config.as_bytes(), "{name}");
    Ok(())
}
