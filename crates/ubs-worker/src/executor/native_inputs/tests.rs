use std::{collections::BTreeMap, fs, io::Write as _, os::unix::fs::symlink, path::Path};

use anyhow::{Context as _, Result};
use md5::{Digest as _, Md5};
use sha2::Sha256;
use ubs_builder::{
    core::{PESIGN_HANDOFF_FEATURE, PESIGN_REPACKAGE_FEATURE, TrustedProfile, validate},
    driver::Cancellation,
    kvm::SelectionError,
};
use ubs_buildrecipe::prjconf::read_config;
use ubs_model::xml::{BuildInfo, buildinfo::BuildDependency};
use ubs_proto::builder::v1;

use super::{
    BuildPlan, MAX_OBJECTS, NativeInputs, ObjectDisk, PROJECT_CERTIFICATE_NAME,
    PROJECT_PUBLIC_KEY_NAME, PackingStopped, PreparedInputs, RecipeFeatures, build, options,
};
use crate::{
    executor::pesign::{Mode, RECIPE as FOLLOWUP_SPEC},
    inputs::{PreparedSource, SOURCES},
    project_certificate::ProjectCertificate,
    project_public_key::ProjectPublicKey,
    session::tests::slfo_project_configs,
};

mod real_corpus;

const CERTIFICATE: &[u8] = include_bytes!("../../../tests/fixtures/project-certificate.pem");
const PUBLIC_KEY: &[u8] = include_bytes!("../../../tests/fixtures/project-public-key.asc");
const CERT_RECIPE: &[u8] = b"Name: sample\n \tObs:\tneedssslcertforbuild\r\n";
const COMBINED_RECIPE: &[u8] =
    b"Name: sample\n \tObs:\tneedssslcertforbuild\r\n \t#\tneedspubkeyforbuild \r\n";
const CERT_CONFIG: &str = "Type: spec\n";

fn profile() -> TrustedProfile {
    TrustedProfile {
        id: "test-v1".into(),
        bootstrap_id: "test-bootstrap".into(),
        bootstrap_sha256: [7; 32],
        isolation: v1::IsolationClass::Kvm,
        architecture: "x86_64".into(),
    }
}

fn limits(disk_bytes: u64) -> v1::BuildLimits {
    v1::BuildLimits {
        budget: Some(v1::build_limits::Budget::StaticBudget(v1::StaticBudget {
            memory_bytes: 4096,
            disk_bytes,
            jobs: 3,
            cpu_limit_millis: 3000,
        })),
        wall_timeout_ms: 5_000,
        log_idle_timeout_ms: 5_000,
        max_log_bytes: 8192,
        max_output_bytes: 8192,
        max_output_files: 2,
        handshake_timeout_ms: 5_000,
        heartbeat_timeout_ms: 5_000,
    }
}

fn identity() -> v1::ServerIdentity {
    v1::ServerIdentity {
        job_id: 42,
        attempt: 2,
        lease_generation: 9,
        lane: v1::BuildLane::Shadow.into(),
    }
}

#[test]
fn packs_pinned_bytes_and_keeps_logical_metadata_and_explicit_empty_lists() -> Result<()> {
    let root = tempfile::tempdir()?;
    let recipe = b"Name: sample\nVersion: 1\nRelease: <RELEASE>\n";
    let package = b"package bytes";
    let config = "Type: spec\nBuildFlags: maxjobs:2 setvcs\n\
                  Macros:\n%example 1\n:Macros\n";
    let recipe_path = root.path().join("recipe");
    let empty_path = root.path().join("empty");
    let package_path = root.path().join("package");
    fs::write(&recipe_path, recipe)?;
    fs::write(&empty_path, [])?;
    fs::write(&package_path, package)?;

    let recipe_name = "_service:stage:sample.spec";
    let recipe_md5 = hex::encode(Md5::digest(recipe));
    let empty_md5 = hex::encode(Md5::digest([]));
    let mut dep = BuildDependency::default();
    dep.name = Some("rpm".into());
    dep.preinstall = Some(true);
    dep.runscripts = Some(false);
    dep.installonly = Some(true);
    dep.version = Some("1".into());
    dep.project = Some("base:project".parse()?);
    dep.repository = Some("standard".parse()?);
    dep.repoarch = Some("x86_64".parse()?);
    dep.package = Some("producer:flavor".parse()?);
    dep.binary = Some("rpm-1.x86_64.rpm".parse()?);
    dep.hdrmd5 = Some("00112233445566778899aabbccddeeff".parse()?);
    let mut info = BuildInfo::default();
    info.project = Some("build:project".parse()?);
    info.repository = Some("standard".parse()?);
    info.package = Some("sample:variant".parse()?);
    info.arch = Some("x86_64".parse()?);
    info.file = Some(recipe_name.into());
    info.config = Some(config.into());
    info.check = Some(false);
    info.release = Some(String::new());
    info.vcs = Some(String::new());
    let listing = format!("{recipe_md5}  {recipe_name}\n{empty_md5}  empty\n");
    let manifest_md5 = hex::encode(Md5::digest(listing));
    info.verifymd5 = Some(manifest_md5.parse()?);
    info.build_dependencies.push(dep.clone());
    let prepared = PreparedInputs {
        native_staged_bytes: 0,
        packages: BTreeMap::from([("rpm".into(), package_path)]),
        dependencies: vec![dep],
        package_pins: BTreeMap::from([(
            "rpm".into(),
            (package.len() as u64, hex::encode(Sha256::digest(package))),
        )]),
        recipe: RecipeFeatures::default(),
        project_certificate: None,
        project_public_key: None,
        pesign_rpms: None,
        sources: vec![
            PreparedSource {
                name: recipe_name.into(),
                path: recipe_path,
                md5: recipe_md5.clone(),
                size: recipe.len() as u64,
                sha256: hex::encode(Sha256::digest(recipe)),
            },
            PreparedSource {
                name: "empty".into(),
                path: empty_path,
                md5: empty_md5,
                size: 0,
                sha256: hex::encode(Sha256::digest([])),
            },
        ],
    };
    let profile = profile();
    let NativeInputs { start, mut objects } = build(
        root.path(),
        &BuildPlan::new(&info)?,
        &prepared,
        ("job-42-shadow", identity(), &Cancellation::default()),
        &profile,
        limits(4096),
        512,
    )?;
    assert_eq!(start.spec_sha256, Sha256::digest(&start.spec).to_vec());
    let validated = validate(
        &start,
        "job-42-shadow",
        &profile,
        objects.as_file().metadata()?.len(),
    )?;
    assert_eq!(validated.recipe(), "sample.spec");
    assert_eq!(validated.budget().jobs, 2);
    assert!(validated.bootstrap().runscripts.is_empty());
    let cancellation = Cancellation::default();
    let select = || {
        crate::executor::native::boot::select(
            &validated,
            objects.as_file(),
            4096,
            &cancellation,
            None,
        )
        .unwrap_err()
    };
    let missing = select();
    assert!(matches!(
        missing.downcast_ref::<SelectionError>(),
        Some(SelectionError::Project(_))
    ));
    assert!(format!("{missing:#}").contains("VMinstall: kernel-ubs"));
    cancellation.stop(v1::StopReason::Canceled);
    assert!(matches!(
        select().downcast_ref::<SelectionError>(),
        Some(SelectionError::Canceled)
    ));
    let spec = validated.spec();
    assert_eq!(
        spec.checks.as_ref().and_then(|policy| policy.recipe_checks),
        Some(false)
    );
    let Some(v1::build_spec::Identity::Server(identity)) = &spec.identity else {
        anyhow::bail!("expected server identity");
    };
    assert_eq!(
        (identity.job_id, identity.attempt, identity.lease_generation),
        (42, 2, 9)
    );
    assert_eq!(identity.lane, v1::BuildLane::Shadow as i32);
    assert_eq!(spec.recipe, recipe_name);
    let target = spec.target.as_ref().context("test target")?;
    assert_eq!(target.package, "sample");
    assert_eq!(target.flavor.as_deref(), Some("variant"));
    let options = spec.options.as_ref().context("test options")?;
    assert_eq!(options.release.as_deref(), Some(""));
    assert_eq!(options.vcs, None);
    assert_eq!(options.disturl, None);
    assert_eq!(
        options.macros,
        [v1::MacroDefinition {
            name: "example".into(),
            value: "1".into()
        }]
    );

    let inputs = spec.inputs.as_ref().context("test inputs")?;
    assert_eq!(inputs.verifymd5.as_deref(), Some(manifest_md5.as_str()));
    let sources = &inputs.sources.as_ref().context("test sources")?.entries;
    assert_eq!(sources.len(), 2);
    let source = &sources[0];
    assert_eq!(
        source.md5.as_deref(),
        Some(hex::decode(recipe_md5)?.as_slice())
    );
    let dependency = &inputs
        .dependencies
        .as_ref()
        .context("test dependencies")?
        .entries[0];
    let flags = dependency.flags.as_ref().context("test flags")?;
    assert_eq!(flags.runscripts, Some(false));
    assert_eq!(flags.installonly, Some(true));
    assert_eq!(flags.noinstall, None);
    let origin = dependency.origin.as_ref().context("test origin")?;
    assert_eq!(origin.project.as_deref(), Some("base:project"));
    assert_eq!(origin.package.as_deref(), Some("producer"));
    assert_eq!(origin.flavor.as_deref(), Some("flavor"));
    let install = inputs.install.as_ref().context("test install")?;
    assert_eq!(
        install
            .preinstall
            .as_ref()
            .context("test preinstall")?
            .object_ids,
        [dependency.object_id]
    );

    let disk = fs::read(objects.path())?;
    assert_eq!(disk.len(), 512);
    assert!(objects.write_all(b"cannot mutate").is_err());
    let payloads = [
        recipe.as_slice(),
        b"",
        config.as_bytes(),
        package.as_slice(),
    ];
    for (blob, expected) in inputs.objects.iter().zip(payloads) {
        let offset = usize::try_from(blob.disk_offset)?;
        let size = usize::try_from(blob.size_bytes)?;
        assert_eq!(&disk[offset..offset + size], expected);
        assert_eq!(blob.sha256, Sha256::digest(expected).to_vec());
    }
    let end = recipe.len() + config.len() + package.len();
    assert_eq!(&disk[end..], &[0; 512][..512 - end]);
    Ok(())
}

fn rpm_inputs(root: &Path, recipe: &[u8]) -> Result<(BuildInfo, PreparedInputs)> {
    recipe_inputs(root, "sample.spec", recipe)
}

fn stage_source(root: &Path, name: &str, recipe: &[u8]) -> Result<PreparedSource> {
    let path = root.join(name);
    fs::write(&path, recipe)?;
    Ok(PreparedSource {
        name: name.into(),
        path,
        md5: hex::encode(Md5::digest(recipe)),
        size: recipe.len() as u64,
        sha256: hex::encode(Sha256::digest(recipe)),
    })
}

fn recipe_inputs(root: &Path, name: &str, recipe: &[u8]) -> Result<(BuildInfo, PreparedInputs)> {
    let source = stage_source(root, name, recipe)?;
    let listing = format!("{}  {}\n", source.md5, source.name);
    let mut info = BuildInfo::default();
    info.file = Some(source.name.clone());
    info.project = Some("build:project".parse()?);
    info.repository = Some("standard".parse()?);
    info.package = Some("sample".parse()?);
    info.arch = Some("x86_64".parse()?);
    info.config = Some(CERT_CONFIG.into());
    info.srcmd5 = Some("00112233445566778899aabbccddeeff".parse()?);
    info.verifymd5 = Some(hex::encode(Md5::digest(listing)).parse()?);
    Ok((
        info,
        PreparedInputs {
            native_staged_bytes: 0,
            packages: BTreeMap::new(),
            dependencies: Vec::new(),
            sources: vec![source],
            package_pins: BTreeMap::new(),
            recipe: RecipeFeatures::default(),
            project_certificate: None,
            project_public_key: None,
            pesign_rpms: None,
        },
    ))
}

fn cert_inputs(root: &Path, recipe: &[u8]) -> Result<(BuildInfo, PreparedInputs)> {
    let (info, mut prepared) = rpm_inputs(root, recipe)?;
    prepared.recipe.needs_project_certificate = true;
    prepared.project_certificate = Some(ProjectCertificate::parse(CERTIFICATE.to_vec())?);
    Ok((info, prepared))
}

fn combined_inputs(root: &Path) -> Result<(BuildInfo, PreparedInputs)> {
    let (info, mut prepared) = cert_inputs(root, COMBINED_RECIPE)?;
    prepared.recipe.needs_project_public_key = true;
    prepared.project_public_key = Some(ProjectPublicKey::parse(PUBLIC_KEY.to_vec())?);
    Ok((info, prepared))
}

fn pack(
    root: &Path,
    info: &BuildInfo,
    prepared: &PreparedInputs,
    root_capacity: u64,
    disk_cap: u64,
) -> Result<NativeInputs> {
    build(
        root,
        &BuildPlan::new(info)?,
        prepared,
        (
            "job-42-shadow",
            v1::ServerIdentity {
                lane: v1::BuildLane::Primary.into(),
                ..identity()
            },
            &Cancellation::default(),
        ),
        &profile(),
        limits(root_capacity),
        disk_cap,
    )
}

#[test]
fn packs_slfo_configs_using_only_native_options_and_buildinfo_install_flags() -> Result<()> {
    const DISK_BYTES: u64 = 1024 * 1024;
    let root = tempfile::tempdir()?;
    let (mut info, mut prepared) = rpm_inputs(root.path(), b"Name: sample\nVersion: 1\n")?;
    info.vcs = Some("git://example.test/sample#revision".into());
    info.ccache = Some("ccache".into());
    info.nodbgpkgs = Some(true);
    info.nosrcpkgs = Some(true);
    info.preinstall_dependencies
        .push("not-a-resolved-bdep".into());
    info.slsaprovenance = Some(true);
    info.obsgendiff = Some(Default::default());
    info.preinstallimage = Some(Default::default());
    info.modules.push("module:stream".into());
    info.modularity_label = Some("module:stream".into());
    let configs = slfo_project_configs();
    // The real SLFO maxjobs directive is active only for i586, not the x86_64 KVM path.
    let i586 = read_config(b"i586", configs[0].as_bytes());
    let i586_options = options(&info, &i586, "i586", v1::RecipeFormat::Rpm)?;
    assert_eq!(i586_options.tools.and_then(|tools| tools.max_jobs), Some(4));
    assert!(i586_options.macros.iter().any(|definition| {
        definition.name == "optflags"
            && definition
                .value
                .starts_with("-fomit-frame-pointer -O2 -Wall ")
    }));

    for name in ["rpm", "bash", "kernel-ubs", "gzip"] {
        let path = root.path().join(name);
        let package = name.as_bytes();
        fs::write(&path, package)?;
        prepared.packages.insert(name.into(), path);
        prepared.package_pins.insert(
            name.into(),
            (package.len() as u64, hex::encode(Sha256::digest(package))),
        );
        let mut dep = BuildDependency::default();
        dep.name = Some(name.into());
        dep.project = Some("SUSE:SLFO:1.2".parse()?);
        dep.repository = Some("standard".parse()?);
        dep.binary = Some(format!("{name}-1.x86_64.rpm").parse()?);
        dep.hdrmd5 = Some("00112233445566778899aabbccddeeff".parse()?);
        dep.annotation = Some("upstream-metadata".into());
        dep.preinstall = (name == "rpm").then_some(true);
        dep.installonly = (name == "rpm").then_some(true);
        dep.runscripts = (name == "bash").then_some(true);
        dep.noinstall = (name == "gzip").then_some(true);
        dep.notmeta = (name == "gzip").then_some(true);
        prepared.dependencies.push(dep);
    }

    let trusted = profile();
    for ((project, consumer), config) in [
        ("SUSE:SLFO:1.2", false),
        ("Replay", false),
        ("Replay", true),
    ]
    .into_iter()
    .zip(configs)
    {
        info.project = Some(project.parse()?);
        info.config = Some(config.into_owned());
        prepared.dependencies[2].vminstall = Some(consumer);
        info.build_dependencies.clone_from(&prepared.dependencies);

        let plan = BuildPlan::new(&info)?;
        assert_eq!(plan.format(), v1::RecipeFormat::Rpm);
        assert_eq!(
            plan.config
                .vminstall
                .iter()
                .any(|name| name == "kernel-ubs"),
            consumer
        );
        assert!(plan.config.buildflag(b"slsaversion").is_some());
        super::validate(&plan, "x86_64", true)?;
        let NativeInputs { start, objects } =
            pack(root.path(), &info, &prepared, DISK_BYTES, DISK_BYTES)?;
        let validated = validate(
            &start,
            "job-42-shadow",
            &trusted,
            objects.as_file().metadata()?.len(),
        )?;
        let spec = validated.spec();
        assert_eq!(spec.format, v1::RecipeFormat::Rpm as i32);
        assert_eq!(
            spec.profile
                .as_ref()
                .context("execution profile")?
                .isolation,
            v1::IsolationClass::Kvm as i32
        );
        assert_eq!(spec.required_features, ["input-v1"]);
        let packed_options = spec.options.as_ref().context("native build options")?;
        assert_eq!(packed_options.vcs, info.vcs);
        assert_eq!(packed_options.tools, None);
        assert!(packed_options.macros.iter().any(|definition| {
            definition.name == "default_firewall_backend" && definition.value == "nftables"
        }));
        assert!(packed_options.macros.iter().any(|definition| {
            definition.name == "optflags" && definition.value.starts_with("-O2 -Wall ")
        }));
        assert!(packed_options.macros.iter().any(|definition| {
            definition.name == "suse_build_hwcaps_libs"
                && definition.value.contains("\\\n#!BuildTarget: ")
        }));
        assert!(!packed_options.macros.iter().any(|definition| {
            matches!(
                definition.name.as_str(),
                "rubygem" | "slsaversion" | "cumulaterpms"
            )
        }));

        let inputs = spec.inputs.as_ref().context("native build inputs")?;
        let install = inputs.install.as_ref().context("native install plan")?;
        assert_eq!(
            install.order_basis,
            v1::InstallOrderBasis::PackageMetadata as i32
        );
        let dependencies = &inputs
            .dependencies
            .as_ref()
            .context("native dependencies")?
            .entries;
        let [rpm, bash, kernel, _gzip] = dependencies.as_slice() else {
            anyhow::bail!("expected four pinned dependencies");
        };
        assert_eq!(validated.bootstrap().preinstall, [rpm.object_id]);
        assert_eq!(validated.bootstrap().runscripts, [bash.object_id]);
        if consumer {
            assert_eq!(validated.bootstrap().vminstall, [kernel.object_id]);
        } else {
            assert!(validated.bootstrap().vminstall.is_empty());
        }
        assert_eq!(
            validated
                .recipe_dependencies()
                .map(|(_, dep)| dep.object_id)
                .collect::<Vec<_>>(),
            [bash.object_id, kernel.object_id]
        );
        assert_eq!(
            validated
                .metadata_dependencies()
                .map(|(_, dep)| dep.object_id)
                .collect::<Vec<_>>(),
            [rpm.object_id, bash.object_id, kernel.object_id]
        );
    }
    Ok(())
}

fn debian_inputs(root: &Path, package: &[u8]) -> Result<(BuildInfo, PreparedInputs)> {
    let (mut info, mut prepared) = cert_inputs(root, b"Format: 3.0 (quilt)\nSource: sample\n")?;
    let recipe = "_service:fetch:sample.dsc";
    info.file = Some(recipe.into());
    info.srcmd5 = None;
    info.verifymd5 = None;
    info.config = Some("Type: dsc\nBinarytype: deb\nBuildFlags: maxjobs:2\n".into());
    info.release = Some("1.1".into());
    prepared.sources[0].name = recipe.into();
    prepared.recipe = RecipeFeatures::default();
    prepared.project_certificate = None;

    let mut dep = BuildDependency::default();
    dep.name = Some("libsample".into());
    dep.arch = Some("x86_64".parse()?);
    dep.epoch = Some("2".into());
    dep.version = Some("1.0-rc1".into());
    dep.release = Some("3+deb12u1".into());
    dep.binary = Some("libsample_1.0-rc1-3+deb12u1_amd64.deb".parse()?);
    dep.vminstall = Some(true);
    let path = root.join("package");
    fs::write(&path, package)?;
    prepared.packages.insert("libsample".into(), path);
    prepared.package_pins.insert(
        "libsample".into(),
        (package.len() as u64, hex::encode(Sha256::digest(package))),
    );
    info.build_dependencies.push(dep.clone());
    prepared.dependencies.push(dep);
    Ok((info, prepared))
}

#[test]
fn selects_only_the_explicit_build_epoch_in_every_format() -> Result<()> {
    let config = ubs_buildrecipe::prjconf::read_config(b"x86_64", b"");
    let mut info = BuildInfo::default();
    info.revtime = Some(1_700_000_000);
    for format in [
        v1::RecipeFormat::Rpm,
        v1::RecipeFormat::Debian,
        v1::RecipeFormat::Arch,
        v1::RecipeFormat::Alpine,
    ] {
        for (supplied, expected) in [
            (None, None),
            (Some(0), None),
            (Some(1_735_689_600), Some(1_735_689_600)),
        ] {
            info.buildtime = supplied;
            assert_eq!(
                options(&info, &config, "x86_64", format)?.buildtime,
                expected
            );
        }
    }
    Ok(())
}

#[test]
fn packs_debian_pins_and_preserves_native_vm_bootstrap_selection() -> Result<()> {
    let root = tempfile::tempdir()?;
    // The disk packer checks archive type, while the isolated installer
    // validates the control and data members before unpacking.
    let (mut info, prepared) = debian_inputs(root.path(), b"!<arch>\n")?;
    info.check = Some(false);
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, 4096, 4096)?;
    let validated = validate(
        &start,
        "job-42-shadow",
        &profile(),
        objects.as_file().metadata()?.len(),
    )?;
    assert_eq!(validated.spec().format(), v1::RecipeFormat::Debian);
    assert_eq!(
        validated
            .spec()
            .checks
            .as_ref()
            .and_then(|policy| policy.recipe_checks),
        Some(false)
    );
    assert_eq!(validated.recipe(), "sample.dsc");
    assert_eq!(validated.budget().jobs, 2);
    let (_, dep) = validated
        .recipe_dependencies()
        .next()
        .context("test dependency")?;
    let nevra = dep.nevra.as_ref().context("test Debian NEVRA")?;
    assert_eq!(nevra.arch.as_deref(), Some("amd64"));
    assert_eq!(nevra.epoch.as_deref(), Some("2"));
    assert_eq!(nevra.version.as_deref(), Some("1.0-rc1"));
    assert_eq!(nevra.release.as_deref(), Some("3+deb12u1"));
    assert_eq!(validated.bootstrap().vminstall, [dep.object_id]);
    info.buildtime = Some(i64::MAX as u64 + 1);
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, 4096, 4096)?;
    let Err(error) = validate(
        &start,
        "job-42-shadow",
        &profile(),
        objects.as_file().metadata()?.len(),
    ) else {
        anyhow::bail!("out-of-range buildtime passed native validation");
    };
    assert!(matches!(
        error,
        ubs_builder::core::ValidationError::Invalid("build time")
    ));
    Ok(())
}

#[test]
fn packs_arch_pins_and_rejects_nonlocal_engine_options() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut info, mut prepared) = debian_inputs(root.path(), b"bound Arch package object")?;
    let recipe = "_service:fetch:PKGBUILD";
    info.file = Some(recipe.into());
    info.config = Some("Type: arch\nBinarytype: arch\nBuildFlags: maxjobs:2\n".into());
    info.check = Some(false);
    prepared.sources[0].name = recipe.into();
    prepared.dependencies[0].arch = Some("any".parse()?);
    prepared.dependencies[0].version = Some("1.0_rc1".into());
    prepared.dependencies[0].release = Some("3".into());
    prepared.dependencies[0].binary = Some("libsample-1.0_rc1-3-any.pkg.tar.zst".parse()?);
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, 4096, 4096)?;
    let validated = validate(
        &start,
        "job-42-shadow",
        &profile(),
        objects.as_file().metadata()?.len(),
    )?;
    assert_eq!(validated.spec().format(), v1::RecipeFormat::Arch);
    assert_eq!(
        validated
            .spec()
            .checks
            .as_ref()
            .and_then(|policy| policy.recipe_checks),
        Some(false)
    );
    assert_eq!(validated.recipe(), "PKGBUILD");
    assert_eq!(validated.budget().jobs, 2);
    let (_, dep) = validated
        .recipe_dependencies()
        .next()
        .context("test dependency")?;
    assert_eq!(
        dep.nevra.as_ref().and_then(|pin| pin.arch.as_deref()),
        Some("any")
    );
    assert_eq!(validated.bootstrap().vminstall, [dep.object_id]);

    info.config = Some("Type: arch\nBuildFlags: buildengine.arch:external\n".into());
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "unsupported native build engine",
    );
    Ok(())
}

#[test]
fn packs_alpine_pins_independent_of_repository_metadata_but_rejects_another_engine() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut info, mut prepared) = debian_inputs(root.path(), b"pinned APK package")?;
    let recipe = "_service:fetch:APKBUILD";
    info.file = Some(recipe.into());
    info.config = Some("Type: apk\nRepotype: apk deb\nBuildFlags: maxjobs:2\n".into());
    info.check = Some(false);
    prepared.sources[0].name = recipe.into();
    let dep = &mut prepared.dependencies[0];
    dep.arch = Some("noarch".parse()?);
    dep.epoch = None;
    dep.version = Some("1.0_rc1".into());
    dep.release = Some("r3".into());
    dep.binary = Some("libsample-1.0_rc1-r3.apk".parse()?);
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, 4096, 4096)?;
    let validated = validate(
        &start,
        "job-42-shadow",
        &profile(),
        objects.as_file().metadata()?.len(),
    )?;
    assert_eq!(validated.spec().format(), v1::RecipeFormat::Alpine);
    assert_eq!(
        validated
            .spec()
            .checks
            .as_ref()
            .and_then(|policy| policy.recipe_checks),
        Some(false)
    );
    assert_eq!(validated.recipe(), "APKBUILD");
    assert_eq!(validated.budget().jobs, 2);
    let (_, dep) = validated
        .recipe_dependencies()
        .next()
        .context("test dependency")?;
    let pin = dep.nevra.as_ref().context("test Alpine pin")?;
    assert_eq!(pin.arch.as_deref(), Some("noarch"));
    assert_eq!(pin.release.as_deref(), Some("r3"));
    assert_eq!(validated.bootstrap().vminstall, [dep.object_id]);

    info.config = Some("Type: apk\nRepotype: apk\nBuildFlags: buildengine.apk:0\n".into());
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "unsupported native build engine",
    );
    Ok(())
}

#[test]
fn rejects_debian_input_with_conflicting_format_or_architecture() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, mut prepared) = debian_inputs(root.path(), b"not a deb")?;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "verified Debian dependency is not an ar archive",
    );
    prepared.dependencies[0].binary = Some("libsample.rpm".parse()?);
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "verified dependency has the wrong native package format",
    );
    let (info, mut prepared) = debian_inputs(root.path(), b"!<arch>\n")?;
    prepared.dependencies[0].arch = Some("aarch64".parse()?);
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "verified Debian dependency filename conflicts with the buildinfo architecture",
    );
    Ok(())
}

fn assert_pack_error(result: Result<NativeInputs>, expected: &str) {
    let Err(error) = result else {
        panic!("expected native input packing to fail with {expected}");
    };
    assert!(error.to_string().contains(expected), "{error:#}");
}

#[test]
fn packs_exact_project_material_bytes_without_changing_source_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, prepared) = combined_inputs(root.path())?;
    let NativeInputs { start, objects } = pack(root.path(), &info, &prepared, 4096, 4096)?;
    let disk = fs::read(objects.path())?;
    let validated = validate(&start, "job-42-shadow", &profile(), disk.len() as u64)?;
    assert_eq!(
        validated
            .spec()
            .checks
            .as_ref()
            .and_then(|policy| policy.recipe_checks),
        Some(true)
    );
    assert!(
        validated
            .spec()
            .required_features
            .iter()
            .any(|feature| feature == PESIGN_HANDOFF_FEATURE)
    );
    assert_eq!(validated.sources()[1].name, PROJECT_CERTIFICATE_NAME);
    assert_eq!(validated.sources()[2].name, PROJECT_PUBLIC_KEY_NAME);
    let inputs = validated.spec().inputs.as_ref().context("test inputs")?;
    assert_eq!(
        inputs.srcmd5.as_deref(),
        info.srcmd5.as_ref().map(|pin| pin.as_str())
    );
    assert_eq!(
        inputs.verifymd5.as_deref(),
        info.verifymd5.as_ref().map(|pin| pin.as_str())
    );
    let sources = &inputs.sources.as_ref().context("test sources")?.entries;
    assert_eq!(sources.len(), 3);
    for (source, (name, bytes)) in sources[1..].iter().zip([
        (PROJECT_CERTIFICATE_NAME, CERTIFICATE),
        (PROJECT_PUBLIC_KEY_NAME, PUBLIC_KEY),
    ]) {
        assert_eq!(source.name, name);
        assert_eq!(
            source.origin,
            Some(v1::InputOrigin {
                kind: v1::InputOriginKind::InternalObs.into(),
                ..Default::default()
            })
        );
        assert_eq!(source.md5.as_deref(), Some(Md5::digest(bytes).as_slice()));
        let blob = inputs
            .objects
            .iter()
            .find(|blob| blob.id == source.object_id)
            .context("missing test project material object")?;
        assert_eq!(blob.size_bytes, bytes.len() as u64);
        assert_eq!(blob.sha256, Sha256::digest(bytes).to_vec());
        let offset = usize::try_from(blob.disk_offset)?;
        assert_eq!(&disk[offset..offset + bytes.len()], bytes);
    }
    Ok(())
}

#[test]
fn repackage_packs_private_sources_but_not_the_project_certificate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut info, mut prepared) = cert_inputs(root.path(), CERT_RECIPE)?;
    prepared.sources[0].name = FOLLOWUP_SPEC.into();
    let mut listing = String::new();
    let mut rpms = std::collections::BTreeSet::new();
    for name in [
        "demo-1-1.x86_64.rpm",
        "demo.cpio.rsasign",
        "demo.cpio.rsasign.sig",
        "pesign-repackage.changes",
    ] {
        let path = root.path().join(name);
        fs::write(&path, name)?;
        if name.ends_with(".rpm") {
            rpms.insert(name.to_owned());
        }
        prepared.sources.push(PreparedSource {
            name: name.to_owned(),
            path,
            md5: hex::encode(Md5::digest(name)),
            size: name.len() as u64,
            sha256: hex::encode(Sha256::digest(name)),
        });
    }
    prepared.pesign_rpms = Some(rpms);
    prepared
        .sources
        .sort_unstable_by(|a, b| a.name.cmp(&b.name));
    for source in &prepared.sources {
        use std::fmt::Write as _;
        writeln!(listing, "{}  {}", source.md5, source.name)?;
    }
    info.verifymd5 = Some(hex::encode(Md5::digest(listing)).parse()?);
    info.followupfile = Some(FOLLOWUP_SPEC.parse()?);
    info.followupsteps = Some(1);
    let plan = BuildPlan::with_mode(&info, Mode::Followup)?;
    let mut identity = identity();
    identity.lane = v1::BuildLane::Primary.into();
    let NativeInputs { start, objects } = build(
        root.path(),
        &plan,
        &prepared,
        ("repackage", identity, &Cancellation::default()),
        &profile(),
        limits(4096),
        4096,
    )?;
    let validated = validate(
        &start,
        "repackage",
        &profile(),
        objects.as_file().metadata()?.len(),
    )?;
    assert_eq!(validated.recipe(), FOLLOWUP_SPEC);
    assert!(
        validated
            .spec()
            .required_features
            .iter()
            .any(|feature| feature == PESIGN_REPACKAGE_FEATURE)
    );
    assert_eq!(
        validated
            .spec()
            .options
            .as_ref()
            .and_then(|options| options.baselibs),
        Some(false),
    );
    assert!(
        validated
            .sources()
            .iter()
            .all(|source| source.name != PROJECT_CERTIFICATE_NAME)
    );
    Ok(())
}

#[test]
fn rejects_missing_certificate_and_changed_recipe_requirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, mut prepared) = cert_inputs(root.path(), CERT_RECIPE)?;
    prepared.project_certificate = None;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "required native project certificate is missing",
    );
    prepared.recipe.needs_project_certificate = false;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "recipe project certificate requirement changed",
    );
    let (info, prepared) = cert_inputs(root.path(), b"Name: sample\n")?;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "recipe project certificate requirement changed",
    );
    Ok(())
}

#[test]
fn rejects_missing_key_and_changed_packed_key_requirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, mut prepared) = combined_inputs(root.path())?;
    prepared.project_public_key = None;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "required native project public key is missing",
    );
    prepared.recipe.needs_project_public_key = false;
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "recipe project public key requirement changed",
    );
    let (info, mut prepared) = cert_inputs(root.path(), CERT_RECIPE)?;
    prepared.recipe.needs_project_public_key = true;
    prepared.project_public_key = Some(ProjectPublicKey::parse(PUBLIC_KEY.to_vec())?);
    assert_pack_error(
        pack(root.path(), &info, &prepared, 4096, 4096),
        "recipe project public key requirement changed",
    );
    Ok(())
}

#[test]
fn rejects_manifest_and_path_collisions_with_project_material() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, mut prepared) = combined_inputs(root.path())?;
    let sources_dir = root.path().join(SOURCES);
    fs::create_dir(&sources_dir)?;
    for (reserved_name, expected) in [
        (
            PROJECT_CERTIFICATE_NAME,
            "native source conflicts with reserved project certificate",
        ),
        (
            PROJECT_PUBLIC_KEY_NAME,
            "native source conflicts with reserved project public key",
        ),
    ] {
        for name in [
            reserved_name.to_owned(),
            format!("_service:scm:{reserved_name}"),
        ] {
            prepared.sources.push(PreparedSource {
                name,
                path: root.path().join("unavailable"),
                md5: String::new(),
                size: 0,
                sha256: String::new(),
            });
            assert_pack_error(pack(root.path(), &info, &prepared, 4096, 4096), expected);
            prepared.sources.pop();
        }
        let reserved = sources_dir.join(reserved_name);
        fs::create_dir(&reserved)?;
        assert_pack_error(pack(root.path(), &info, &prepared, 4096, 4096), expected);
        fs::remove_dir(&reserved)?;
        symlink("missing", &reserved)?;
        assert_pack_error(pack(root.path(), &info, &prepared, 4096, 4096), expected);
        fs::remove_file(&reserved)?;
    }
    Ok(())
}

#[test]
fn preflight_charges_project_material_to_root_disk_and_object_limits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (info, mut prepared) = combined_inputs(root.path())?;
    let input_size =
        (COMBINED_RECIPE.len() + CERT_CONFIG.len() + CERTIFICATE.len() + PUBLIC_KEY.len()) as u64;
    let disk_size = input_size.next_multiple_of(512);
    assert!(
        (input_size - PUBLIC_KEY.len() as u64).next_multiple_of(512) < disk_size,
        "key must move the test input to a new disk sector"
    );
    // A missing source would fail if packing started before validating the budget.
    fs::remove_file(&prepared.sources[0].path)?;
    assert_pack_error(
        pack(root.path(), &info, &prepared, input_size - 1, disk_size),
        "native inputs exceed the guest writable root",
    );
    assert_pack_error(
        pack(root.path(), &info, &prepared, input_size, disk_size - 1),
        "native object disk exceeds its byte limit",
    );
    for index in prepared.sources.len()..MAX_OBJECTS - 2 {
        prepared.sources.push(PreparedSource {
            name: format!("source-{index}"),
            path: root.path().join("unavailable"),
            md5: String::new(),
            size: 0,
            sha256: String::new(),
        });
    }
    assert_pack_error(
        pack(root.path(), &info, &prepared, input_size, disk_size),
        "too many native build input objects",
    );
    Ok(())
}

#[test]
fn rejects_changed_pins_and_applies_size_limit_to_sector_padding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cancel = Cancellation::default();
    let payload = root.path().join("payload");
    fs::write(&payload, b"actual")?;
    let mut disk = ObjectDisk::new(root.path(), 1023, 2048, 2, &cancel)?;
    assert!(
        disk.file(&payload, 6, &hex::encode(Sha256::digest(b"pinned")))
            .is_err()
    );

    let mut disk = ObjectDisk::new(root.path(), 1023, 2048, 2, &cancel)?;
    disk.bytes(&[1; 512])?;
    assert!(
        disk.bytes(b"x").is_err(),
        "513 bytes need 1024 bytes of object disk"
    );

    let mut disk = ObjectDisk::new(root.path(), 1024, 512, 2, &cancel)?;
    disk.bytes(&[1; 512])?;
    assert!(
        disk.bytes(b"x").is_err(),
        "raw input does not fit the guest root"
    );
    Ok(())
}

#[test]
fn rejects_recipes_requesting_unavailable_obs_inputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cancel = Cancellation::default();
    for recipe in [
        b"Name: sample\n# needsbinariesforbuild\n".as_slice(),
        b"Name: sample\nObs: needsappxsslcertforbuild\n",
    ] {
        let mut disk = ObjectDisk::new(root.path(), 512, 512, 1, &cancel)?;
        disk.bytes(recipe)?;
        assert!(disk.inspect_recipe(recipe.len() as u64).is_err());
    }
    Ok(())
}

#[test]
fn scans_packed_latin1_recipe_for_required_features() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cancel = Cancellation::default();
    let recipe = b"Name: sample\nObs: needssslcertforbuild\n%changelog\n- Andr\xe9\n";
    let mut disk = ObjectDisk::new(root.path(), 512, 512, 1, &cancel)?;
    disk.bytes(recipe)?;
    assert!(
        disk.inspect_recipe(recipe.len() as u64)?
            .needs_project_certificate
    );
    Ok(())
}

#[test]
fn a_stop_before_copying_objects_keeps_the_first_reason() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cancel = Cancellation::default();
    let mut disk = ObjectDisk::new(root.path(), 512, 512, 1, &cancel)?;
    cancel.stop(v1::StopReason::LeaseExpired);
    cancel.stop(v1::StopReason::Canceled);
    let error = disk
        .bytes(b"project settings")
        .expect_err("canceled object copy must fail");
    assert!(matches!(
        error.downcast_ref::<PackingStopped>(),
        Some(PackingStopped(v1::StopReason::LeaseExpired))
    ));
    Ok(())
}

#[test]
fn unrelated_build_flags_order_and_warnings_do_not_change_native_options() -> Result<()> {
    let mut info = BuildInfo::default();
    info.vcs = Some("git://example.test/sample#revision".into());
    let baseline = read_config(b"x86_64", b"Type: spec\nBuildFlags: maxjobs:4 setvcs\n");
    let expected = options(&info, &baseline, "x86_64", v1::RecipeFormat::Rpm)?;
    let config = read_config(
        b"x86_64",
        b"Type: spec\nBuildFlags: maxjobs:4 setvcs vmfsoptions:nodirindex slsaversion:v1\n\
          Order: foo:bar\nFutureDirective: opaque\n\
          Singleexport: build-metadata\nTarget: aarch64-linux\nHostarch: aarch64\n",
    );
    assert!(!config.order.is_empty());
    assert!(!config.warnings.is_empty());
    assert_eq!(
        options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)?,
        expected
    );
    Ok(())
}

#[test]
fn only_active_nodisturl_suppresses_the_assigned_disturl() -> Result<()> {
    let mut info = BuildInfo::default();
    info.disturl = Some("obs://example.test/project/standard/sample".into());
    for (flags, expected) in [
        ("", info.disturl.as_deref()),
        ("nodisturl:0", info.disturl.as_deref()),
        ("nodisturl", None),
    ] {
        let text = format!("Type: spec\nBuildFlags: {flags}\n");
        let config = read_config(b"x86_64", text.as_bytes());
        let selected = options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)?;
        assert_eq!(selected.disturl.as_deref(), expected, "{flags}");
    }
    Ok(())
}

#[test]
fn rejects_invalid_native_maxjobs() {
    let info = BuildInfo::default();
    for value in ["many", "-1", "4294967296"] {
        let text = format!("Type: spec\nBuildFlags: maxjobs:{value}\n");
        let config = read_config(b"x86_64", text.as_bytes());
        let error = options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)
            .expect_err("invalid maxjobs was accepted");
        assert!(
            error.to_string().contains("invalid native maxjobs"),
            "{error:#}"
        );
    }
}

#[test]
fn ignores_builder_owned_macros_without_copying_recipe_directives() -> Result<()> {
    let info = BuildInfo::default();
    for definition in [
        "%_topdir /other",
        "%_topdir() /other",
        "%_topdir /other \\\ncontinued",
        "%undefine _topdir",
        "%example-bad value",
    ] {
        let text = format!("Macros:\n{definition}\n:Macros\n");
        let config = read_config(b"x86_64", text.as_bytes());
        assert!(
            options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)?
                .macros
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn adapts_empty_and_continued_macros_without_splitting_definitions() -> Result<()> {
    let info = BuildInfo::default();
    let config = read_config(
        b"x86_64",
        b"Macros:\n%example old\n%empty\n%with_args(a:b) %1\n%continued first \\\n\
          %_topdir /not-a-definition \\\n%also_not_a_definition 1\n:Macros\n\
          Macros:\n%example new\n:Macros\n",
    );
    let selected = options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)?;
    assert_eq!(
        selected.macros,
        [
            v1::MacroDefinition {
                name: "example".into(),
                value: "new".into(),
            },
            v1::MacroDefinition {
                name: "empty".into(),
                value: "%{nil}".into(),
            },
            v1::MacroDefinition {
                name: "continued".into(),
                value: "first \\\n%_topdir /not-a-definition \\\n%also_not_a_definition 1".into(),
            },
        ]
    );
    Ok(())
}

#[test]
fn rejects_nul_in_project_macros() {
    let info = BuildInfo::default();
    for (definition, expected) in [
        ("%example value\0bad", "project macro value"),
        ("%example() value\0bad", "project macro value"),
        ("%example value \\\nmore\0bad", "project macro value"),
    ] {
        let text = format!("Macros:\n{definition}\n:Macros\n");
        let config = read_config(b"x86_64", text.as_bytes());
        let error = options(&info, &config, "x86_64", v1::RecipeFormat::Rpm)
            .expect_err("injected project macro was accepted");
        assert!(error.to_string().contains(expected), "{error:#}");
    }
}

#[test]
fn non_rpm_options_ignore_rpm_settings_and_skip_macro_parsing() -> Result<()> {
    let mut info = BuildInfo::default();
    info.release = Some("resolved-release".into());
    info.debuginfo = Some(true);
    info.vcs = Some("git://example.test/sample#revision".into());
    let config = read_config(
        b"x86_64",
        b"Type: dsc\nBuildFlags: setvcs maxjobs:2\n\
          Release: <B_CNT>\nReleaseprg: custom\nReleasesuffix: local\n\
          Macros:\n%example value\0bad\n:Macros\n",
    );
    let selected = options(&info, &config, "x86_64", v1::RecipeFormat::Debian)?;
    assert_eq!(
        selected,
        v1::BuildOptions {
            release: info.release,
            tools: Some(v1::BuildToolConfig {
                max_jobs: Some(2),
                debian: None,
            }),
            ..Default::default()
        }
    );
    Ok(())
}

#[test]
fn rejects_conflicting_resolved_bootstrap_flags() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut info, _) = rpm_inputs(root.path(), b"Name: sample\nVersion: 1\n")?;
    let assert_rejected = |info: &BuildInfo, expected: &str| -> Result<()> {
        let error = super::validate(&BuildPlan::new(info)?, "x86_64", true)
            .expect_err("unsupported native dependency directives were accepted");
        assert!(error.to_string().contains(expected), "{error:#}");
        Ok(())
    };

    let mut dep = BuildDependency::default();
    dep.name = Some("rpm".into());
    dep.hdrmd5 = Some("00112233445566778899aabbccddeeff".parse()?);
    dep.noinstall = Some(true);
    dep.vminstall = Some(true);
    info.build_dependencies.push(dep);
    assert_rejected(&info, "noinstall dependency requests native bootstrap")?;
    Ok(())
}
