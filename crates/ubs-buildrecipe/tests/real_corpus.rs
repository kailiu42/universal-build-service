mod common;

use std::{fs, path::Path, str};

use anyhow::{Result, ensure};
use bstr::{BString, ByteSlice};
use common::Kind;
use ubs_buildrecipe::{
    macros::MacroTable,
    prjconf::{
        BuildConfig, FlagValue, add_distmacro, effective_format, merged_config, read_ubs_config,
    },
    recipe::{RecipeContext, RecipeInfo, parse_typed},
    spec::{SpecOptions, SpecParser},
};
use ubs_model::types::{RecipeType, RepositoryFormat};

const X86: &[u8] = b"x86_64";
const SLFO: (&str, &str) = (
    "SUSE:SLFO:1.2",
    include_str!("../../../deploy/staging/seed/slfo.prjconf"),
);
const LEAP: (&str, &str) = (
    "openSUSE:Leap:16.0",
    include_str!("../../../deploy/staging/seed/prjconf"),
);
const OPENEULER: (&str, &str) = (
    "openEuler-24.03-LTS-SP4:everything",
    include_str!("../../../testdata/recipe/real-corpus/prjconf/openeuler-sp4/input.conf"),
);
const DEBIAN: &str =
    include_str!("../../../testdata/recipe/real-corpus/prjconf/debian-12/input.conf");
const ARCH: &str =
    include_str!("../../../testdata/recipe/real-corpus/prjconf/arch-core/input.conf");
const ALPINE: &str = include_str!("upstream/configs/alpine.conf");
const ALMALINUX: &str =
    include_str!("../../../testdata/recipe/real-corpus/prjconf/almalinux-8-module/input.conf");

fn check_family(kind: Kind, family: &str) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/recipe/real-corpus")
        .join(family);
    let mut cases = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            cases.push(entry.path());
        }
    }
    ensure!(
        cases.len() >= 15,
        "{family}: expected at least 15 upstream cases, found {}",
        cases.len()
    );
    cases.sort_unstable();
    for case in cases {
        common::check_golden(kind, &case)?;
    }
    Ok(())
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_prjconf() -> Result<()> {
    check_family(Kind::Prjconf, "prjconf")?;
    let legacy = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/obs-build-configs");
    for name in [
        "alp",
        "alpine-obs-bridge",
        "amazonlinux-2023",
        "sle-15-sp7-layered",
    ] {
        common::check_golden(Kind::Prjconf, &legacy.join(name))?;
    }
    Ok(())
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_spec() -> Result<()> {
    check_family(Kind::Spec, "spec")?;
    common::check_golden(
        Kind::Spec,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opensc/suse-opensc-latin1"),
    )
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_debian_dsc() -> Result<()> {
    check_family(Kind::Recipe, "debian-dsc")
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_debian_control() -> Result<()> {
    check_family(Kind::Recipe, "debian-control")
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_arch() -> Result<()> {
    check_family(Kind::Recipe, "arch")
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn upstream_alpine() -> Result<()> {
    check_family(Kind::Recipe, "alpine")
}

fn project_config(arch: &[u8], layers: &[(&str, &str)], format: RepositoryFormat) -> BuildConfig {
    let project = layers.last().expect("project config layer").0;
    let combined = merged_config(
        project,
        layers.iter().map(|&(name, text)| (name, "standard", text)),
    )
    .expect("at least one config layer");
    let config = read_ubs_config(arch, combined.as_bytes());
    assert_eq!(config.parse_error, None, "{project}/{arch:?}");
    assert_eq!(effective_format(&config), Ok(format), "{project}/{arch:?}");
    assert_eq!(config.recipe_type, format.recipe());
    assert_eq!(config.binarytype, format.binary());
    config
}

fn flag<'a>(config: &'a BuildConfig, name: &[u8]) -> Option<&'a [u8]> {
    config.buildflag(name).map(FlagValue::as_bytes)
}

fn has(items: &[BString], expected: &str) -> bool {
    items.iter().any(|item| item == expected)
}

fn recipe(config: &BuildConfig, ty: RecipeType, package: &str, input: &[u8]) -> RecipeInfo {
    parse_typed(
        ty,
        config,
        input,
        &RecipeContext::for_package(package.as_bytes()),
    )
    .unwrap_or_else(|err| panic!("{package}/{:?}: {err}", config.arch))
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn rpm_project_configs_preserve_active_flags_and_macros() {
    let slfo = project_config(X86, &[SLFO], RepositoryFormat::Rpm);
    assert_eq!(flag(&slfo, b"slsaversion"), Some(b"v1".as_slice()));
    assert_eq!(slfo.buildflag(b"cumulaterpms"), Some(&FlagValue::Enabled));
    assert_eq!(flag(&slfo, b"genmetaalgo"), Some(b"1".as_slice()));
    assert_eq!(flag(&slfo, b"signflavor"), Some(b"2023-05-10".as_slice()));
    assert!(has(&slfo.buildflags, "excludebuild:meson:test"));
    assert!(!has(&slfo.buildflags, "onlybuild:zlib"));
    assert!(has(&slfo.preinstall, "rpm"));
    assert!(has(&slfo.required, "rpm-build"));

    let i586 = project_config(b"i586", &[SLFO], RepositoryFormat::Rpm);
    assert!(has(&i586.buildflags, "onlybuild:zlib"));
    assert!(has(&i586.buildflags, "onlybuild:boost:base"));
    let s390x = project_config(b"s390x", &[SLFO], RepositoryFormat::Rpm);
    assert_eq!(flag(&s390x, b"signflavor"), Some(b"2025-01-22".as_slice()));
    assert!(!has(&s390x.buildflags, "onlybuild:zlib"));
    let expand_hwcaps = |config: &BuildConfig| {
        MacroTable::from_definitions(&config.macros)
            .expand_line(b"%{?suse_build_hwcaps_libs}")
            .expect("SLFO hwcaps macro expands")
    };
    let hwcaps = expand_hwcaps(&slfo);
    let text = str::from_utf8(&hwcaps).expect("ASCII hwcaps macro");
    assert!(text.contains("#!BuildTarget: x86_64_v3-linux,x86_64-linux"));
    assert!(text.contains("#!BuildConstraint: hardware:cpu:flag x86-64-v3"));
    assert!(expand_hwcaps(&s390x).is_empty());

    let leap = project_config(X86, &[SLFO, LEAP], RepositoryFormat::Rpm);
    assert_eq!(
        leap.repotype,
        [BString::from("rpm-md:sha512:filelists-ext")]
    );
    assert_eq!(flag(&leap, b"genmetaalgo"), Some(b"1".as_slice()));
    assert_eq!(flag(&leap, b"logidlelimit"), Some(b"5400".as_slice()));
    assert!(leap.preferh.contains(b"Leap-release".as_slice()));
    assert!(leap.preferh.contains(b"dummy-release".as_slice()));

    let openeuler = project_config(X86, &[OPENEULER], RepositoryFormat::Rpm);
    assert!(has(&openeuler.preinstall, "openEuler-rpm-config"));
    assert!(has(&openeuler.preinstall, "rpm-build"));
    assert!(openeuler.preferh.contains(b"protobuf-java".as_slice()));
    assert_eq!(
        MacroTable::from_definitions(&openeuler.macros)
            .expand_line(b"%{vendorversion} %{_vendor} %{dist}")
            .expect("openEuler RPM distribution macros")
            .as_slice(),
        b"openEuler-24.03-LTS-SP4 openEuler .oe2403sp4",
    );

    let alma = project_config(X86, &[("AlmaLinux:8", ALMALINUX)], RepositoryFormat::Rpm);
    assert_eq!(alma.modules, Some(vec![BString::from("common")]));
    assert_eq!(
        alma.expandflag(b"module").map(FlagValue::as_bytes),
        Some(b"common".as_slice()),
    );
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn rpm_recipes_preserve_split_packages_flavors_and_non_utf8() {
    let config = project_config(X86, &[SLFO, LEAP], RepositoryFormat::Rpm);
    let zlib = recipe(
        &config,
        RecipeType::Spec,
        "zlib",
        include_bytes!("../../../testdata/recipe/real-corpus/spec/opensuse-zlib/input.spec"),
    );
    assert_eq!(zlib.name, Some("zlib".into()));
    assert_eq!(zlib.version, Some("1.3.1".into()));
    assert!(has(&zlib.deps, "libtool"));
    // OBS's subpacks includes the nominal source name even when only the
    // separately named binary packages have %files sections.
    assert_eq!(
        zlib.subpacks,
        [
            "zlib",
            "libz1",
            "zlib-devel",
            "zlib-devel-static",
            "libminizip1",
            "minizip-devel",
            "zlib-testsuite"
        ]
        .map(BString::from),
    );
    let baselibs = include_str!("../../../testdata/recipe/real-corpus/baselibs.conf");
    let companion_packages: Vec<_> = baselibs
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .collect();
    assert_eq!(
        companion_packages,
        ["libz1", "zlib-devel", "zlib-devel-static", "libminizip1"]
    );
    assert!(
        companion_packages
            .iter()
            .all(|package| has(&zlib.subpacks[1..], package))
    );

    let multi = include_str!("../../../testdata/recipe/real-corpus/_multibuild");
    let python = include_bytes!(
        "../../../testdata/recipe/real-corpus/spec/opensuse-python313-nogil-base/input.spec"
    );
    let flavors: Vec<_> = multi
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("<package>")?
                .strip_suffix("</package>")
        })
        .collect();
    assert_eq!(flavors, ["base", "doc", "nogil", "nogil-base"]);
    for (flavor, (name, output, docs)) in flavors.into_iter().zip([
        ("python313-core", "python313-base", false),
        ("python313-documentation", "python313-doc", true),
        ("python313-nogil", "python313-nogil-tk", false),
        ("python313-nogil-nogil-core", "python313-nogil-base", false),
    ]) {
        let parsed = recipe(
            &config,
            RecipeType::Spec,
            &format!("python313:{flavor}"),
            python,
        );
        assert_eq!(parsed.name, Some(name.into()), "{flavor}");
        assert_eq!(parsed.version, Some("3.13.18".into()), "{flavor}");
        assert!(
            has(&parsed.subpacks, output),
            "{flavor}: {:?}",
            parsed.subpacks
        );
        assert_eq!(
            has(&parsed.deps, "python3-Sphinx >= 4.0.0"),
            docs,
            "{flavor}"
        );
    }

    let openeuler = project_config(X86, &[OPENEULER], RepositoryFormat::Rpm);
    let sp4 = recipe(
        &openeuler,
        RecipeType::Spec,
        "zlib",
        include_bytes!("../../../testdata/recipe/real-corpus/spec/openeuler-sp4-zlib/input.spec"),
    );
    assert_eq!(sp4.name, Some("zlib".into()));
    assert_eq!(sp4.version, Some("1.2.13".into()));
    assert_eq!(sp4.release, Some("7".into()));
    assert!(has(&sp4.deps, "autoconf"));
    assert!(has(&sp4.subpacks, "minizip-devel"));

    let latin1 = include_bytes!("fixtures/opensc/suse-opensc-latin1/input.spec");
    assert!(!latin1.is_utf8());
    let opensc = recipe(&config, RecipeType::Spec, "opensc", latin1);
    assert_eq!(opensc.name, Some("opensc".into()));
    assert_eq!(opensc.version, Some("0.11.9".into()));
    assert!(has(&opensc.deps, "pcsc-lite-devel"));
    assert_eq!(
        opensc.subpacks,
        ["opensc", "libopensc2", "opensc-devel"].map(BString::from)
    );
    let description = SpecParser::new(&config)
        .parse(
            latin1,
            &RecipeContext::for_package(b"opensc"),
            SpecOptions {
                with_description: true,
                ..SpecOptions::obs_backend()
            },
        )
        .expect("Latin-1 OpenSC spec")
        .description
        .expect("OpenSC package description");
    assert!(description.contains_str(b"Timo Ter\xe4s"));
}

#[test]
#[ignore = "real distribution corpus; run in the dedicated recipe-corpus CI job"]
fn non_rpm_recipes_use_the_distribution_format_and_dependencies() {
    let mut deb = project_config(X86, &[("Debian:12", DEBIAN)], RepositoryFormat::Debian);
    assert_eq!(deb.repotype, [BString::from("debian")]);
    assert!(has(&deb.preinstall, "debianutils"));
    assert!(has(&deb.vminstall, "binutils"));
    assert_eq!(deb.required, [BString::from("build-essential")]);
    assert_eq!(deb.order.get(b"user-setup:base-files".as_slice()), Some(&1));
    assert!(deb.preferh.contains(b"build-essential:make".as_slice()));
    assert!(deb.ignoreh.contains(b"pwdutils:openslp".as_slice()));
    let dsc = include_bytes!(
        "../../../testdata/recipe/real-corpus/debian-dsc/bookworm-zlib/zlib_1.2.13.dfsg-1.dsc"
    );
    let control = include_bytes!(
        "../../../testdata/recipe/real-corpus/debian-control/bookworm-zlib/debian/control"
    );
    for (input, version) in [
        (dsc.as_slice(), Some("1:1.2.13.dfsg")),
        (control.as_slice(), None),
    ] {
        let parsed = recipe(&deb, RecipeType::Dsc, "zlib", input);
        assert_eq!(parsed.name, Some("zlib".into()));
        assert_eq!(parsed.version, version.map(BString::from));
        assert_eq!(
            parsed.deps,
            ["debhelper >= 13", "gcc-multilib", "dpkg-dev >= 1.16.1"].map(BString::from)
        );
    }
    add_distmacro(&mut deb, b"deb_build_profiles nobiarch");
    assert!(!has(
        &recipe(&deb, RecipeType::Dsc, "zlib", dsc).deps,
        "gcc-multilib"
    ));

    let arch = project_config(X86, &[("Arch:Core", ARCH)], RepositoryFormat::Arch);
    assert_eq!(arch.repotype, [BString::from("arch")]);
    assert!(has(&arch.preinstall, "pacman"));
    assert!(has(&arch.vminstall, "util-linux"));
    assert!(has(&arch.required, "gcc"));
    let zlib = recipe(
        &arch,
        RecipeType::Arch,
        "zlib",
        include_bytes!("../../../testdata/recipe/real-corpus/arch/zlib-1.4/PKGBUILD"),
    );
    assert_eq!(zlib.name, Some("zlib".into()));
    assert_eq!(zlib.version, Some("1.4".into()));
    assert_eq!(zlib.exclarch, Some(vec!["x86_64".into()]));
    // The runtime dependencies declared inside package_* functions are not
    // top-level dependencies of the build.
    assert!(zlib.deps.is_empty());

    // The upstream Alpine base predates UBS's explicit APK publication policy;
    // add a repository layer, not a modification to the upstream source.
    let base = read_ubs_config(X86, ALPINE.as_bytes());
    assert_eq!(base.parse_error, None);
    assert_eq!(base.recipe_type, "apk");
    assert_eq!(base.binarytype, "apk");
    assert!(base.repotype.is_empty());
    for (cpu, repo_arch) in [(X86, "x86_64"), (b"i586".as_slice(), "x86")] {
        let alpine = project_config(
            cpu,
            &[("Alpine", ALPINE), ("Alpine:Corpus", "Repotype: apk\n")],
            RepositoryFormat::Apk,
        );
        assert_eq!(alpine.repotype, [BString::from("apk")]);
        assert_eq!(
            alpine.repourl,
            [BString::from(format!(
                "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/{repo_arch}/"
            ))],
        );
        assert!(has(&alpine.preinstall, "apk-tools"));
        assert!(has(&alpine.required, "build-base"));
        let curl = recipe(
            &alpine,
            RecipeType::Apk,
            "curl",
            include_bytes!("../../../testdata/recipe/real-corpus/alpine/curl/APKBUILD"),
        );
        assert_eq!(curl.name, Some("curl".into()));
        assert_eq!(curl.version, Some("8.14.1".into()));
        assert_eq!(
            curl.deps,
            [
                "ca-certificates-bundle",
                "groff",
                "perl",
                "brotli-dev",
                "c-ares-dev",
                "libidn2-dev",
                "libpsl-dev",
                "nghttp2-dev",
                "openssl-dev>3",
                "zlib-dev",
                "zstd-dev",
                "nghttp2",
                "python3",
            ]
            .map(BString::from)
        );
        assert_eq!(curl.release, Some("r4".into()));
    }
}
