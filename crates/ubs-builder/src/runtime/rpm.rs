// SPDX-License-Identifier: Apache-2.0

mod buildtime;
mod changelog;
mod check_files;
#[cfg(test)]
mod corpus;
mod header;

pub(crate) use header::read_boot_rpm;
mod order;
mod recipe;

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context as _, Result, bail, ensure};
use rpm::CompressionType;
use rustix::fs::{Mode, OFlags, open, openat};
use ubs_proto::builder::v1::{
    self, CheckKind, CheckOutcome, CheckResult, CheckSeverity, FileRole, Outcome, Phase,
};

use order::Package;

use super::{Context, LogPhase, WorkerControl, archive, tool_status};
use crate::core::{PESIGN_REPACKAGE_FEATURE, ValidatedSpec, validate_output_name};

pub(super) const RPM_TOPDIR: &str = "/ubs-build";
pub(super) const RPM_SOURCES: &str = "ubs-build/SOURCES";
pub(super) const RPM_RPMS: &str = "ubs-build/RPMS";
pub(super) const RPM_SRPMS: &str = "ubs-build/SRPMS";

const RPM: &str = "/usr/bin/rpm";
const RPMBUILD: &str = "/usr/bin/rpmbuild";
const DYNAMIC_EXIT: i32 = 11;

pub(super) fn install(context: &mut Context<'_>) -> Result<()> {
    context.phase(Phase::Bootstrap)?;
    let spec = context.spec;
    let root = context.root;
    let work = context.work;
    let BootstrapOrder {
        packages,
        transaction: order,
        payloads: bootstrap_order,
    } = context.with_heartbeat(|control| bootstrap(spec, root, work, control))?;
    ensure!(
        present(root, "usr/bin/rpm")?,
        "project Preinstall must provide {RPM}"
    );
    let scripts: BTreeSet<_> = spec.bootstrap().runscripts.iter().copied().collect();
    let mut rpmdb = transaction_rpm(root);
    rpmdb.arg("--initdb");
    checked(context, &mut rpmdb, "initialize RPM database")?;
    if !order.is_empty() {
        // Validate the exact closed dependency set before executing any scriptlet.
        let mut transaction = transaction_rpm(root);
        transaction.args(["--test", "--noscripts", "--notriggers"]);
        install_args(root, &mut transaction, &packages, order.iter().copied())?;
        checked(context, &mut transaction, "check offline RPM transaction")?;
    }

    let early: Vec<_> = bootstrap_order
        .into_iter()
        .filter(|&index| scripts.contains(&packages[index].id))
        .collect();
    if !early.is_empty() {
        let mut transaction = transaction_rpm(root);
        // The complete transaction was validated above; the temporary
        // bootstrap subset may have prerequisites installed only later.
        transaction.arg("--nodeps");
        install_args(root, &mut transaction, &packages, early.iter().copied())?;
        checked_install(context, &mut transaction, "run bootstrap RPM scriptlets")?;
    }
    let early: BTreeSet<_> = early.into_iter().collect();
    context.phase(Phase::Install)?;
    let rest: Vec<_> = order
        .into_iter()
        .filter(|index| !early.contains(index))
        .collect();
    if !rest.is_empty() {
        let mut transaction = transaction_rpm(root);
        install_args(root, &mut transaction, &packages, rest)?;
        checked_install(
            context,
            &mut transaction,
            "install offline RPM dependencies",
        )?;
    }
    Ok(())
}

pub(super) fn build(context: &mut Context<'_>) -> Result<()> {
    let spec = context.spec;
    let wire = spec.spec();
    let repackage = wire
        .required_features
        .iter()
        .any(|name| name == PESIGN_REPACKAGE_FEATURE);
    let baselibs = wire.options.as_ref().and_then(|options| options.baselibs) == Some(true);
    let mode = if repackage {
        recipe::BuildMode::Repackage
    } else {
        recipe::BuildMode::Build
    };
    let mut build = context.internal_phase(
        LogPhase::BuildrootInit,
        "Prepare RPM build environment",
        |context| prepare_build(context, mode, repackage, baselibs),
    )?;
    context.package_build("rpmbuild", "Build RPM packages", |context| {
        let (status, stderr) = context.capture_stderr(&mut build)?;
        if !status.success() {
            if launcher_failure(status) {
                bail!("cannot start isolated rpmbuild: {status}");
            }
            context.report.outcome = Outcome::RecipeFailure as i32;
            if status.code() == Some(DYNAMIC_EXIT) {
                context.report.unmet_dynamic_requirements = dynamic_requirements(context, &stderr)?;
            }
            bail!("rpmbuild {} failed: {status}", mode.arg());
        }
        Ok(())
    })?;

    if baselibs {
        make_baselibs(context)?;
    }
    context.phase(Phase::Check)?;
    run_checks(context)
}

fn prepare_build(
    context: &mut Context<'_>,
    mode: recipe::BuildMode,
    repackage: bool,
    baselibs: bool,
) -> Result<Command> {
    let spec = context.spec;
    let wire = spec.spec();
    context.prepare_identity()?;
    context.phase(Phase::Build)?;
    if !repackage {
        buildtime::run(context).context("prepare RPM buildtime services")?;
    }
    let inside_recipe = format!("/{RPM_SOURCES}/{}", spec.recipe());
    let mut components = PathBuf::from(RPM_SOURCES);
    components.push(spec.recipe());
    let host_recipe = checked_path(context.root, &components)?;
    ensure!(
        fs::symlink_metadata(&host_recipe)?.is_file(),
        "RPM recipe is not a regular file"
    );
    let changelog = if repackage {
        None
    } else {
        changelog(context, &inside_recipe)?
    };
    if spec.pesign_handoff() || repackage || baselibs {
        let top = checked_path(context.root, Path::new(RPM_TOPDIR.trim_start_matches('/')))?;
        use std::io::Write;
        // BRP's rpm query and the repackage recipe's nested rpmbuild do not
        // inherit the outer command's --define flags.
        File::create_new(top.join(".rpmmacros"))?
            .write_all(b"%_topdir /ubs-build\n%_disable_source_fetch 1\n")?;
    }
    // Recipe errors here are distinct from inability to spawn the build tool.
    if !repackage && let Err(error) = recipe::prepare(wire, &host_recipe, changelog.as_deref()) {
        context.report.outcome = Outcome::RecipeFailure as i32;
        return Err(error.context("prepare RPM recipe"));
    }
    let mut build = chroot(context.root, RPMBUILD, true);
    let suppress_checks =
        recipe::rpmbuild_argv(&mut build, wire, spec.budget().jobs, &inside_recipe, mode);
    context.log(if suppress_checks {
        b"recipe_checks=disabled format=rpm action=--nocheck\n"
    } else {
        b"recipe_checks=enabled format=rpm action=tool-decides\n"
    })?;
    Ok(build)
}

struct BootstrapOrder {
    packages: Vec<Package>,
    transaction: Vec<usize>,
    payloads: Vec<usize>,
}

fn bootstrap(
    spec: &ValidatedSpec,
    root: &Path,
    work: &Path,
    control: &WorkerControl<'_>,
) -> Result<BootstrapOrder> {
    let check_running = || control.check_running();
    let packages = package_metadata(spec, work, &check_running)?;
    let installed: Vec<_> = packages.iter().map(|package| package.install).collect();
    let transaction = spec.order(&order::prerequisites(
        &packages,
        &installed,
        &check_running,
    )?)?;
    check_running()?;

    let bootstrap = spec.bootstrap();
    let vm = spec.spec().profile.as_ref().is_some_and(|profile| {
        matches!(
            v1::IsolationClass::try_from(profile.isolation),
            Ok(v1::IsolationClass::Kvm | v1::IsolationClass::Kata),
        )
    });
    let mut bootstrap_ids: BTreeSet<_> = bootstrap.preinstall.iter().copied().collect();
    if vm {
        bootstrap_ids.extend(bootstrap.vminstall.iter().copied());
    }
    let payloads: Vec<_> = packages
        .iter()
        .map(|package| bootstrap_ids.contains(&package.id))
        .collect();
    let payloads: Vec<_> = spec
        .order(&order::prerequisites(&packages, &payloads, &check_running)?)?
        .into_iter()
        .filter(|&index| payloads[index])
        .collect();

    let root = File::open(root)?;
    let mut archive_limits = archive::ArchiveLimits {
        bytes: spec.budget().disk_bytes,
        files: 250_000,
    };
    // Lay down usrmerge aliases before any payload can create directories at
    // those paths. Keep the graph order within each group and for Runscripts.
    for providers in [true, false] {
        for &index in &payloads {
            let package = &packages[index];
            if package.provides_usrmerge_links == providers {
                check_running()?;
                unpack_bootstrap(&root, package, &mut archive_limits, control)?;
            }
        }
    }
    check_running()?;
    Ok(BootstrapOrder {
        packages,
        transaction,
        payloads,
    })
}

fn package_metadata(
    spec: &ValidatedSpec,
    work: &Path,
    check_running: &impl Fn() -> Result<()>,
) -> Result<Vec<Package>> {
    let dependencies = spec
        .spec()
        .inputs
        .as_ref()
        .and_then(|inputs| inputs.dependencies.as_ref())
        .map_or(&[][..], |list| list.entries.as_slice());
    dependencies
        .iter()
        .map(|dependency| {
            check_running()?;
            load_dependency(work, dependency)
                .with_context(|| format!("read RPM dependency object {}", dependency.object_id))
        })
        .collect()
}

fn load_dependency(work: &Path, dependency: &v1::Dependency) -> Result<Package> {
    let path = work
        .join("objects")
        .join(format!("{}.rpm", dependency.object_id));
    let metadata = header::read(&mut File::open(&path)?)?;
    header::verify_nevra(
        &metadata,
        dependency.nevra.as_ref().context("missing RPM NEVRA")?,
    )?;
    if let Some(pin) = &dependency.hdrmd5 {
        header::verify_hdrmd5(&metadata, pin)?;
    }
    let install = !dependency
        .flags
        .as_ref()
        .is_some_and(|flags| flags.noinstall == Some(true));
    let (provides_usrmerge_links, requirements, provides) = if install {
        (
            header::verify_inventory(&metadata)?,
            metadata.get_requires()?,
            metadata.get_provides()?,
        )
    } else {
        (false, Vec::new(), Vec::new())
    };
    Ok(Package {
        id: dependency.object_id,
        install,
        provides_usrmerge_links,
        path,
        requirements,
        provides,
    })
}

fn unpack_bootstrap(
    root: &File,
    package: &Package,
    archive_limits: &mut archive::ArchiveLimits,
    control: &WorkerControl<'_>,
) -> Result<()> {
    let mut file = File::open(&package.path)?;
    // The object was already authenticated and its metadata was bounded and
    // parsed before this phase. Do not spool the expanded package to disk.
    let compressor = header::read(&mut file)?.get_payload_compressor()?;
    // Check both compressed input and decoded output: either side can make
    // progress for many reads before the other side needs another buffer.
    let input = BufReader::new(Interruptible {
        inner: file,
        control,
    });
    let input: Box<dyn Read + '_> = match compressor {
        CompressionType::None => Box::new(input),
        CompressionType::Gzip => Box::new(flate2::bufread::GzDecoder::new(input)),
        CompressionType::Bzip2 => Box::new(bzip2::bufread::BzDecoder::new(input)),
        CompressionType::Xz => {
            Box::new(lzma_rust2::XzReader::new_mem_limit(input, false, 64 * 1024))
        }
        CompressionType::Zstd => Box::new(
            ruzstd::decoding::StreamingDecoder::new_with_max_window_size(input, 64 * 1024 * 1024)?,
        ),
    };
    let input = Interruptible {
        inner: input,
        control,
    };
    archive::extract_cpio_preserving_mounts(
        input,
        root,
        archive_limits,
        &["proc", "run", "run/lock", "dev", "dev/pts", "dev/shm"],
    )
    .with_context(|| format!("extract RPM bootstrap dependency object {}", package.id))?;
    Ok(())
}

struct Interruptible<'a, 'run, R> {
    inner: R,
    control: &'a WorkerControl<'run>,
}

impl<R: Read> Read for Interruptible<'_, '_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.control.check_running().map_err(io::Error::other)?;
        self.inner.read(output)
    }
}

fn transaction_rpm(root: &Path) -> Command {
    // Use the distribution's RPM database path and backend, just like rpmbuild.
    let mut command = chroot(root, RPM, false);
    command.arg("--noplugins").envs([
        ("HOME", "/"),
        ("SYSTEMD_OFFLINE", "1"),
        ("YAST_IS_RUNNING", "instsys"),
    ]);
    command
}

fn install_args(
    root: &Path,
    command: &mut Command,
    packages: &[Package],
    indices: impl IntoIterator<Item = usize>,
) -> Result<()> {
    // Bytes and package identities were pinned independently before RPM sees
    // them. Leave digest and dependency checking on; no keyring or fetching.
    command.args(["--install", "--nosignature", "--"]);
    for index in indices {
        let relative = packages[index].path.strip_prefix(root)?;
        command.arg(Path::new("/").join(relative));
    }
    Ok(())
}

fn chroot(root: &Path, program: &str, build_user: bool) -> Command {
    let mut command = Command::new("/usr/bin/chroot");
    if build_user {
        command.args(["--userspec=399:399", "--groups=399"]);
    }
    command.arg(root).arg(program);
    command.env("HOME", if build_user { RPM_TOPDIR } else { "/root" });
    command.env("LC_ALL", "C");
    command
}

fn checked(context: &mut Context<'_>, command: &mut Command, label: &str) -> Result<()> {
    let status = context.command(command)?;
    ensure!(status.success(), "{label}: {status}");
    Ok(())
}

fn checked_install(context: &mut Context<'_>, command: &mut Command, label: &str) -> Result<()> {
    let (status, stderr) = context.capture_stderr(command)?;
    ensure!(status.success(), "{label}: {status}");
    // RPM can leave the transaction exit status at zero for a failed
    // non-critical scriptlet, e.g. a %post. The build still lacks the exact
    // environment requested by its install plan.
    if let Some(failure) = scriptlet_failure(&String::from_utf8_lossy(&stderr)) {
        bail!("{label}: {failure}");
    }
    Ok(())
}

fn scriptlet_failure(stderr: &str) -> Option<&str> {
    stderr.lines().find(|line| {
        let Some(detail) = line
            .strip_prefix("warning: ")
            .or_else(|| line.strip_prefix("error: "))
        else {
            return false;
        };
        (detail.starts_with('%') && detail.contains(") scriptlet failed"))
            || detail.starts_with("lua script failed:")
    })
}

fn launcher_failure(status: ExitStatus) -> bool {
    // GNU chroot reserves these for setup/exec errors. An inability to
    // execute the tool is not evidence of a failing recipe.
    matches!(status.code(), Some(125..=127))
}

fn changelog(context: &mut Context<'_>, recipe: &str) -> Result<Option<Vec<u8>>> {
    let spec = context.spec;
    let sources = spec.sources().iter().map(|source| source.name.as_str());
    if spec
        .spec()
        .options
        .as_ref()
        .and_then(|options| options.changelog)
        != Some(true)
        || !sources.clone().any(|name| name.ends_with(".changes"))
    {
        return Ok(None);
    }
    if !present(context.root, "usr/lib/build/changelog2spec")? {
        let Some(name) = changelog::select(spec.recipe(), sources) else {
            return Ok(None);
        };
        let relative = Path::new(RPM_SOURCES).join(name);
        return read_changelog(context.root, &relative)
            .with_context(|| format!("generate RPM changelog from /{}", relative.display()));
    }
    let mut converter = chroot(context.root, "/usr/lib/build/changelog2spec", true);
    converter.args(["--file", recipe]);
    let (status, output) = context.capture(&mut converter)?;
    ensure!(status.success(), "generate RPM changelog: {status}");
    Ok((!output.is_empty()).then_some(output))
}

fn read_changelog(root: &Path, relative: &Path) -> Result<Option<Vec<u8>>> {
    let path = match checked_path(root, relative) {
        Ok(path) => path,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(metadata.is_file(), "not a regular file");
    let limit = changelog::MAX_CHANGELOG_BYTES as u64;
    ensure!(metadata.len() <= limit, "input exceeds size limit");
    let mut input = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut input)?;
    ensure!(
        input.len() <= changelog::MAX_CHANGELOG_BYTES,
        "input exceeds size limit"
    );
    changelog::convert(&input)
}

fn make_baselibs(context: &mut Context<'_>) -> Result<()> {
    let pkgs = rpm_products(context, RPM_RPMS)?;
    if pkgs.is_empty() {
        return Ok(());
    }
    let has_global_config = present(context.root, "usr/lib/build/baselibs_global.conf")?;
    // The global config requires baselibs generation. Never use a helper
    // from outside the build root to satisfy it.
    if !present(context.root, "usr/lib/build/mkbaselibs")? {
        ensure!(
            !has_global_config,
            "/usr/lib/build/baselibs_global.conf is present but /usr/lib/build/mkbaselibs is missing in the build root"
        );
        return context.log(b"Warning: mkbaselibs missing in build root, skipping baselibs\n");
    }
    let mut command = chroot(context.root, "/usr/lib/build/mkbaselibs", true);
    if has_global_config {
        command.args(["-c", "/usr/lib/build/baselibs_global.conf"]);
    }
    if present(context.root, "ubs-build/SOURCES/baselibs.conf")? {
        command.args(["-c", "/ubs-build/SOURCES/baselibs.conf"]);
    } else if present(context.root, "usr/lib/build/baselibs.conf")? {
        command.args(["-c", "/usr/lib/build/baselibs.conf"]);
    }
    if let Some(buildtime) = context
        .spec
        .spec()
        .options
        .as_ref()
        .and_then(|options| options.buildtime)
    {
        command.env("SOURCE_DATE_EPOCH", buildtime.to_string());
    }
    command.args(pkgs.iter().map(|pkg| Path::new("/").join(pkg)));
    checked(context, &mut command, "generate RPM baselibs")
}

fn dynamic_requirements(context: &Context<'_>, stderr: &[u8]) -> Result<Vec<String>> {
    let mut products = rpm_products(context, RPM_SRPMS)?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".buildreqs.nosrc.rpm"))
        });
    let Some(product) = products.next() else {
        // RPM may use the same status for ordinary missing static requirements,
        // in which case it does not write a generated requirements package.
        return Ok(Vec::new());
    };
    ensure!(
        products.next().is_none(),
        "multiple generated RPM requirements packages"
    );
    let metadata = header::read(&mut File::open(context.root.join(product))?)?;
    ensure!(
        metadata.is_source_package(),
        "generated requirements are not a source RPM"
    );
    let declared: BTreeSet<_> = metadata
        .get_requires()?
        .into_iter()
        .filter(|require| !require.name.starts_with("rpmlib("))
        .map(|require| require.to_string())
        .collect();
    parse_unmet(stderr, &declared)
}

fn parse_unmet(stderr: &[u8], declared: &BTreeSet<String>) -> Result<Vec<String>> {
    let stderr = String::from_utf8_lossy(stderr);
    let mut missing = BTreeSet::new();
    for line in stderr.lines().filter_map(|line| line.strip_prefix('\t')) {
        // Split at the last delimiter: a native expression may itself contain
        // spaces or text matching the delimiter.
        if let Some((requirement, _)) = line.rsplit_once(" is needed by ")
            && let Some(requirement) = declared.get(requirement.trim_end())
        {
            missing.insert(requirement.clone());
        }
    }
    ensure!(
        !missing.is_empty(),
        "rpmbuild did not identify the unmet dynamic requirements"
    );
    Ok(missing.into_iter().collect())
}

fn run_checks(context: &mut Context<'_>) -> Result<()> {
    let Some(policy) = &context.spec.spec().checks else {
        return Ok(());
    };
    for rule in &policy.post_checks {
        let kind = CheckKind::try_from(rule.kind)?;
        let severity = CheckSeverity::try_from(rule.severity)?;
        let fatal = severity == CheckSeverity::Fatal;
        let (name, (outcome, raw)) = match kind {
            CheckKind::Postcheck => ("postcheck", postchecks(context)?),
            CheckKind::Rpmlint => ("rpmlint", rpmlint(context)?),
            CheckKind::FileValidation => {
                let validated = context.internal_phase(
                    LogPhase::PostCheck,
                    "Validate RPM file metadata",
                    |context| validate_files(context),
                );
                let success = match validated {
                    Ok(()) => CheckOutcome::Passed,
                    Err(error) if context.data_failed => return Err(error),
                    Err(error) => {
                        context.log(format!("RPM file validation: {error:#}\n").as_bytes())?;
                        CheckOutcome::Failed
                    }
                };
                ("file_validation", (success, None))
            }
            CheckKind::Unspecified => bail!("invalid RPM check kind"),
        };
        let outcome = if outcome == CheckOutcome::Failed && !fatal {
            CheckOutcome::Warning
        } else {
            outcome
        };
        context.report.checks.push(CheckResult {
            name: name.into(),
            outcome: outcome as i32,
            tool_status: raw.map(tool_status),
        });
        if outcome == CheckOutcome::Failed {
            if raw.is_none_or(|status| !launcher_failure(status)) {
                context.report.outcome = Outcome::RecipeFailure as i32;
            }
            bail!("RPM {name} check failed");
        }
    }
    Ok(())
}

type Check = (CheckOutcome, Option<ExitStatus>);

fn postchecks(context: &mut Context<'_>) -> Result<Check> {
    let mut last = None;
    for directory in ["usr/lib/build/checks", "usr/lib/build/post-build-checks"] {
        if !present(context.root, directory)? {
            continue;
        }
        let directory = checked_path(context.root, Path::new(directory))?;
        let mut scripts = fs::read_dir(directory)?.collect::<io::Result<Vec<_>>>()?;
        scripts.sort_unstable_by_key(fs::DirEntry::file_name);
        for script in scripts {
            let metadata = fs::symlink_metadata(script.path())?;
            if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
            let path = Path::new("/").join(script.path().strip_prefix(context.root)?);
            let mut command = chroot(
                context.root,
                path.to_str().context("invalid check name")?,
                true,
            );
            command.envs([("BUILD_ROOT", "/"), ("TOPDIR", RPM_TOPDIR)]);
            let status = context.internal_phase(
                LogPhase::PostCheck,
                "Run RPM post-build check script",
                |context| context.command(&mut command),
            )?;
            if !status.success() {
                return Ok((CheckOutcome::Failed, Some(status)));
            }
            last = Some(status);
        }
    }
    Ok((
        last.map_or(CheckOutcome::Skipped, |_| CheckOutcome::Passed),
        last,
    ))
}

fn rpmlint(context: &mut Context<'_>) -> Result<Check> {
    let mut tool = None;
    for path in ["opt/testing/bin/rpmlint", "usr/bin/rpmlint"] {
        if present(context.root, path)? {
            tool = Some(format!("/{path}"));
            break;
        }
    }
    let Some(tool) = tool else {
        return Ok((CheckOutcome::Skipped, None));
    };
    let mut packages = rpm_products(context, RPM_RPMS)?;
    packages.extend(rpm_products(context, RPM_SRPMS)?);
    if packages.is_empty() {
        return Ok((CheckOutcome::Skipped, None));
    }
    let mut command = chroot(context.root, &tool, true);
    command
        .arg("--info")
        .args(packages.iter().map(|path| Path::new("/").join(path)));
    let status = context.log_phase(
        LogPhase::PostCheck,
        "ubs-builder",
        Some("rpmlint"),
        "Run rpmlint",
        |context| context.command(&mut command),
    )?;
    Ok((
        if status.success() {
            CheckOutcome::Passed
        } else {
            CheckOutcome::Failed
        },
        Some(status),
    ))
}

fn validate_files(context: &Context<'_>) -> Result<()> {
    for (tree, source) in [(RPM_RPMS, false), (RPM_SRPMS, true)] {
        for path in rpm_products(context, tree)? {
            let metadata = header::read(&mut File::open(context.root.join(&path))?)
                .with_context(|| format!("read {}", path.display()))?;
            ensure!(
                metadata.is_source_package() == source,
                "misplaced RPM {}",
                path.display()
            );
            if !source {
                check_files::validate(&metadata.header)
                    .with_context(|| format!("validate {}", path.display()))?;
            }
        }
    }
    Ok(())
}

// Commands have been stopped before inspection: no child can swap an
// inspected path between symlink checks and the following open.
fn checked_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            bail!("invalid RPM work path");
        };
        path.push(part);
        ensure!(
            !fs::symlink_metadata(&path)?.is_symlink(),
            "symlink in RPM work path"
        );
    }
    Ok(path)
}

fn present(root: &Path, relative: &str) -> Result<bool> {
    let relative = Path::new(relative);
    let directory = relative.parent().context("missing RPM command directory")?;
    let directory = match checked_path(root, directory) {
        Ok(directory) => directory,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let path = directory.join(relative.file_name().context("missing RPM command name")?);
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn rpm_products(context: &Context<'_>, tree: &str) -> Result<Vec<PathBuf>> {
    let tree = checked_path(context.root, Path::new(tree))?;
    let mut pending = vec![(tree, 0)];
    let mut output = Vec::new();
    let mut scanned = 0;
    let max_rpms = context
        .spec
        .spec()
        .limits
        .as_ref()
        .context("missing output limits")?
        .max_output_files;
    while let Some((directory, depth)) = pending.pop() {
        context.check_running()?;
        ensure!(depth < 16, "RPM output directory is too deep");
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            scanned += 1;
            ensure!(scanned <= 250_000, "too many RPM output entries");
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push((path, depth + 1));
            } else if path.extension().is_some_and(|ext| ext == "rpm") {
                ensure!(kind.is_file(), "non-regular RPM output {}", path.display());
                ensure!(output.len() < max_rpms as usize, "too many RPM outputs");
                output.push(path.strip_prefix(context.root)?.to_owned());
            }
        }
    }
    output.sort_unstable();
    Ok(output)
}

pub(super) fn package_name(file: &mut File) -> Result<String> {
    let name = header::read(file)?.get_name()?.to_owned();
    file.rewind()?;
    Ok(name)
}

pub(super) fn artifact_role(file: &mut File, main_package: &str) -> Result<FileRole> {
    let metadata = header::read(file)?;
    file.rewind()?;
    output_role(&metadata, main_package)
}

pub(super) fn pesign_rpm(file: &mut File, name: &str) -> Result<rpm::PackageMetadata> {
    let metadata = header::read(file).with_context(|| format!("read PESIGN RPM {name}"))?;
    ensure!(
        output_name_matches(&metadata, name)?,
        "PESIGN RPM filename disagrees with header: {name}"
    );
    Ok(metadata)
}

fn output_role(metadata: &rpm::PackageMetadata, main_package: &str) -> Result<FileRole> {
    Ok(if metadata.is_source_package() {
        FileRole::SourcePackage
    } else if metadata.get_name()? == main_package {
        FileRole::MainPackage
    } else {
        FileRole::Package
    })
}

/// Verify the identities and roles of staged RPMs independently of the guest.
///
/// The driver must already have verified the file sizes and digests and reaped
/// the guest. This inspects bounded RPM headers without reading payloads again.
///
/// # Errors
/// Rejects missing, non-regular, or malformed artifacts, names that disagree with
/// their headers, and manifests without exactly one source RPM and at least one
/// binary RPM.
pub(super) fn verify_rpm_artifacts(staging: &Path, manifest: &v1::Manifest) -> Result<()> {
    let directory = open(
        staging,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let inspect = |entry: &v1::FileEntry| -> Result<rpm::PackageMetadata> {
        validate_output_name(&entry.relative_name)?;
        let mut file = File::from(openat(
            &directory,
            entry.relative_name.as_str(),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        let file_meta = file.metadata()?;
        ensure!(
            file_meta.is_file() && file_meta.len() == entry.size_bytes,
            "invalid staged artifact {:?}",
            entry.relative_name
        );
        let meta = header::read(&mut file)
            .with_context(|| format!("read staged RPM header {:?}", entry.relative_name))?;
        ensure!(
            output_name_matches(&meta, &entry.relative_name)?,
            "staged RPM name disagrees with header: {:?}",
            entry.relative_name
        );
        Ok(meta)
    };
    let is_source = |entry: &v1::FileEntry| entry.role == FileRole::SourcePackage as i32;
    let mut sources = manifest.files.iter().filter(|entry| is_source(entry));
    let source = sources.next().context("missing staged source RPM")?;
    ensure!(
        sources.next().is_none(),
        "expected exactly one staged source RPM"
    );
    let main = {
        let meta = inspect(source)?;
        ensure!(
            meta.is_source_package(),
            "staged source RPM is not a source package"
        );
        meta.get_name()?.to_owned()
    };
    let mut has_binary = false;
    for entry in manifest.files.iter().filter(|entry| !is_source(entry)) {
        let role = output_role(&inspect(entry)?, &main)?;
        ensure!(
            role != FileRole::SourcePackage && entry.role == role as i32,
            "staged RPM role disagrees with header: {:?}",
            entry.relative_name
        );
        has_binary = true;
    }
    ensure!(has_binary, "missing staged binary RPM");
    Ok(())
}

fn output_name_matches(meta: &rpm::PackageMetadata, filename: &str) -> Result<bool> {
    let package = meta.get_name()?;
    let version = meta.get_version()?;
    let release = meta.get_release()?;
    let suffix = filename
        .strip_prefix(package)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_prefix(version))
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_prefix(release))
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".rpm"));
    if meta.is_source_package() {
        Ok(matches!(suffix, Some("src" | "nosrc")))
    } else {
        Ok(suffix == Some(meta.get_arch()?))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeSet,
        fs::{self, File},
        io::{self, Write as _},
        path::Path,
        sync::Mutex,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, Result};
    use prost::Message;
    use rpm::{
        BuildConfig, FileOptions, Header, HeaderEntry, IndexData, IndexTag, Lead, PackageBuilder,
        PackageMetadata,
    };
    use sha2::{Digest, Sha256};
    use ubs_proto::builder::{PROTOCOL_MINOR, v1};
    use v1::{FileEntry, FileRole, Manifest};

    use super::super::{Context, Credits, Inbox, Outputs, Wire, disk, guest};
    use super::{CompressionType, WorkerControl, bootstrap, verify_rpm_artifacts};
    use crate::{
        core::{
            tests::{RUN, profile, spec, start},
            validate,
        },
        driver::Cancellation,
    };

    fn with_test_context(
        spec: &crate::core::ValidatedSpec,
        root: &Path,
        test: impl FnOnce(&mut Context<'_>, &Cancellation) -> Result<()>,
    ) -> Result<()> {
        let mut control = io::sink();
        let mut wire = Wire {
            outputs: Outputs {
                control: &mut control,
                data: None,
                control_seq: 0,
            },
            run_id: RUN,
            minor: PROTOCOL_MINOR,
            scratch: Vec::new(),
            data_scratch: Vec::new(),
            sequences: [0; 3],
            digest: [0; 32],
        };
        let cancellation = Cancellation::default();
        let now = Instant::now();
        let mut context = Context {
            spec,
            root,
            cgroup: None,
            procfs: "/proc",
            launcher: guest::ToolLauncher::Direct,
            work: root,
            objects: &tempfile::tempfile()?,
            report: v1::BuildReport::default(),
            wire: &mut wire,
            cancellation: &cancellation,
            credits: &Credits {
                log_end: Default::default(),
                files: Mutex::default(),
                verified: Default::default(),
                inbox: Mutex::new(Inbox::Open(0)),
                log_limit: 0,
                file_limit: 0,
                byte_limit: 0,
            },
            started: now,
            deadline: now + Duration::from_secs(1),
            idle: Duration::from_secs(1),
            log_limit: 0,
            log_offset: 0,
            data_failed: false,
            log_tool_status: None,
            current: None,
            peak_disk: disk::DiskPeak::new(disk::DiskSource::SharedFilesystem),
            last_heartbeat: now,
            heartbeat_interval: Duration::from_secs(1),
        };
        test(&mut context, &cancellation)
    }

    #[test]
    fn rpm_install_reports_missing_preinstall_rpm() -> Result<()> {
        let spec = validate(&start(spec().encode_to_vec()), RUN, &profile(), 2)?;
        let root = tempfile::tempdir()?;
        with_test_context(&spec, root.path(), |context, _| {
            let error = super::install(context).expect_err("missing bootstrap RPM");
            assert_eq!(
                error.to_string(),
                "project Preinstall must provide /usr/bin/rpm"
            );
            Ok(())
        })
    }

    fn with_baselibs_context(test: impl FnOnce(&mut Context<'_>) -> Result<()>) -> Result<()> {
        let spec = validate(&start(spec().encode_to_vec()), RUN, &profile(), 2)?;
        let root = tempfile::tempdir()?;
        let rpms = root.path().join(super::RPM_RPMS);
        fs::create_dir_all(&rpms)?;
        File::create(rpms.join("demo-1-1.x86_64.rpm"))?;
        fs::create_dir_all(root.path().join("usr/lib/build"))?;
        with_test_context(&spec, root.path(), |context, _| test(context))
    }

    #[test]
    fn baselibs_skips_when_helper_and_global_config_are_missing() -> Result<()> {
        with_baselibs_context(super::make_baselibs)
    }

    #[test]
    fn baselibs_fails_when_global_config_exists_without_helper() -> Result<()> {
        with_baselibs_context(|context| {
            File::create(context.root.join("usr/lib/build/baselibs_global.conf"))?;
            let error = super::make_baselibs(context).expect_err("missing mkbaselibs");
            assert_eq!(
                error.to_string(),
                "/usr/lib/build/baselibs_global.conf is present but /usr/lib/build/mkbaselibs is missing in the build root"
            );
            Ok(())
        })
    }

    #[test]
    fn changelog_prepares_rpm_spec_without_guest_converter() -> Result<()> {
        let mut spec = spec();
        let inputs = spec.inputs.as_mut().context("missing inputs")?;
        let mut changes = inputs.objects[0].clone();
        changes.id = 2;
        changes.disk_offset = 1;
        inputs.objects.push(changes);
        inputs
            .sources
            .as_mut()
            .context("missing sources")?
            .entries
            .push(v1::Source {
                object_id: 2,
                name: "demo.changes".into(),
                ..Default::default()
            });
        let disabled = validate(&start(spec.encode_to_vec()), RUN, &profile(), 2)?;
        spec.options.as_mut().context("missing options")?.changelog = Some(true);
        let spec = validate(&start(spec.encode_to_vec()), RUN, &profile(), 2)?;
        let root = tempfile::tempdir()?;
        let sources = root.path().join(super::RPM_SOURCES);
        fs::create_dir_all(&sources)?;
        let inside_recipe = "/ubs-build/SOURCES/demo.spec";
        let recipe = sources.join("demo.spec");
        let changes = sources.join("demo.changes");
        let original = b"Name: demo\n%changelog\n\n%files\n/usr/bin/demo\n";
        fs::write(&recipe, original)?;
        fs::write(
            &changes,
            b"-------------------------------------------------------------------\n\
              Wed Jan  1 12:34:56 UTC 2025 - Author Name <a@b.com>\n\n\
              - Mention %{name} literally.\n",
        )?;
        with_test_context(&disabled, root.path(), |context, _| {
            assert_eq!(super::changelog(context, inside_recipe)?, None);
            Ok(())
        })?;
        with_test_context(&spec, root.path(), |context, cancellation| {
            let changelog = super::changelog(context, inside_recipe)?;
            super::recipe::prepare(spec.spec(), &recipe, changelog.as_deref())?;
            assert_eq!(
                fs::read(&recipe)?,
                b"Name: demo\n%files\n/usr/bin/demo\n\n%changelog\n\
                  * Wed Jan  1 2025 Author Name <a@b.com>\n\
                  - Mention %%{name} literally.\n"
            );

            fs::write(&recipe, original)?;
            fs::remove_file(&changes)?;
            assert_eq!(super::changelog(context, inside_recipe)?, None);
            File::create(&changes)?;
            let changelog = super::changelog(context, inside_recipe)?;
            super::recipe::prepare(spec.spec(), &recipe, changelog.as_deref())?;
            assert_eq!(fs::read(&recipe)?, original);

            File::create(&changes)?.set_len(super::changelog::MAX_CHANGELOG_BYTES as u64 + 1)?;
            let error =
                super::changelog(context, inside_recipe).expect_err("oversized native changelog");
            assert!(
                format!("{error:#}")
                    .contains("/ubs-build/SOURCES/demo.changes: input exceeds size limit")
            );

            fs::remove_file(&changes)?;
            std::os::unix::fs::symlink(&recipe, &changes)?;
            let error =
                super::changelog(context, inside_recipe).expect_err("symlinked native changelog");
            assert!(
                format!("{error:#}")
                    .contains("/ubs-build/SOURCES/demo.changes: symlink in RPM work path")
            );

            // A present converter still takes the command path, even when the
            // native path would reject the source. Stop before spawning chroot.
            let converter = root.path().join("usr/lib/build");
            fs::create_dir_all(&converter)?;
            File::create(converter.join("changelog2spec"))?;
            cancellation.stop(v1::StopReason::Canceled);
            let error = super::changelog(context, inside_recipe).expect_err("stopped guest tool");
            assert_eq!(error.to_string(), "build was stopped");
            Ok(())
        })
    }

    fn stage_rpm(staging: &Path, name: &str, role: FileRole) -> Result<FileEntry> {
        let string = |tag: IndexTag, value: &str| {
            HeaderEntry::new(tag.into(), IndexData::StringTag(value.into()))
        };
        let header_type = if role == FileRole::SourcePackage {
            HeaderEntry::new(
                IndexTag::RPMTAG_SOURCEPACKAGE.into(),
                IndexData::Int32(vec![1]),
            )
        } else {
            string(IndexTag::RPMTAG_SOURCERPM, "zlib-1-1.src.rpm")
        };
        let nvr = format!("{name}-1-1");
        let metadata = PackageMetadata {
            lead: Lead::new(&nvr),
            signature: Header::new_empty(),
            header: Header::from_entries(
                [
                    string(IndexTag::RPMTAG_NAME, name),
                    string(IndexTag::RPMTAG_VERSION, "1"),
                    string(IndexTag::RPMTAG_RELEASE, "1"),
                    string(IndexTag::RPMTAG_ARCH, "x86_64"),
                    header_type,
                ],
                IndexTag::RPMTAG_HEADERIMMUTABLE,
            ),
        };
        let suffix = if role == FileRole::SourcePackage {
            "src"
        } else {
            "x86_64"
        };
        let relative_name = format!("{nvr}.{suffix}.rpm");
        let mut file = File::create(staging.join(&relative_name))?;
        metadata.write(&mut file)?;
        // The bounded header reader requires a byte after the headers but does not parse it.
        file.write_all(&[0])?;
        Ok(FileEntry {
            relative_name,
            size_bytes: file.metadata()?.len(),
            role: role as i32,
            ..Default::default()
        })
    }

    fn assert_staged_rpm_error(staging: &Path, manifest: &Manifest, expected: &str) {
        let error = verify_rpm_artifacts(staging, manifest).expect_err("invalid staged RPMs");
        assert!(error.to_string().contains(expected), "{error:#}");
    }

    #[test]
    fn staged_rpm_accepts_binaries_with_different_names_from_source() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let staging = staging.path();
        let manifest = Manifest {
            files: vec![
                stage_rpm(staging, "zlib", FileRole::SourcePackage)?,
                stage_rpm(staging, "libz1", FileRole::Package)?,
                stage_rpm(staging, "zlib-devel", FileRole::Package)?,
            ],
        };
        verify_rpm_artifacts(staging, &manifest)
    }

    #[test]
    fn staged_rpm_requires_main_role_for_same_name_binary() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let staging = staging.path();
        let mut manifest = Manifest {
            files: vec![
                stage_rpm(staging, "zlib", FileRole::SourcePackage)?,
                stage_rpm(staging, "zlib", FileRole::MainPackage)?,
            ],
        };
        verify_rpm_artifacts(staging, &manifest)?;
        manifest.files[1].role = FileRole::Package as i32;
        assert_staged_rpm_error(staging, &manifest, "staged RPM role disagrees with header");
        Ok(())
    }

    #[test]
    fn staged_rpm_requires_one_source_and_at_least_one_binary() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let staging = staging.path();
        let source = stage_rpm(staging, "zlib", FileRole::SourcePackage)?;
        let binary = stage_rpm(staging, "libz1", FileRole::Package)?;
        let other_source = stage_rpm(staging, "other", FileRole::SourcePackage)?;
        for (files, diagnostic) in [
            (vec![source.clone()], "missing staged binary RPM"),
            (vec![binary.clone()], "missing staged source RPM"),
            (
                vec![source, binary, other_source],
                "expected exactly one staged source RPM",
            ),
        ] {
            assert_staged_rpm_error(staging, &Manifest { files }, diagnostic);
        }
        Ok(())
    }

    #[test]
    fn staged_rpm_rejects_false_role_and_filename() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let staging = staging.path();
        let mut manifest = Manifest {
            files: vec![
                stage_rpm(staging, "zlib", FileRole::SourcePackage)?,
                stage_rpm(staging, "libz1", FileRole::Package)?,
            ],
        };
        manifest.files[1].role = FileRole::MainPackage as i32;
        assert_staged_rpm_error(staging, &manifest, "staged RPM role disagrees with header");

        let binary = &mut manifest.files[1];
        binary.role = FileRole::Package as i32;
        let wrong_name = "libz1-2-1.x86_64.rpm";
        fs::rename(
            staging.join(&binary.relative_name),
            staging.join(wrong_name),
        )?;
        binary.relative_name = wrong_name.into();
        assert_staged_rpm_error(staging, &manifest, "staged RPM name disagrees with header");
        Ok(())
    }

    #[test]
    fn staged_rpm_rejects_wrong_size_non_regular_and_empty_binaries() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let staging = staging.path();
        let mut manifest = Manifest {
            files: vec![
                stage_rpm(staging, "zlib", FileRole::SourcePackage)?,
                stage_rpm(staging, "libz1", FileRole::Package)?,
            ],
        };
        let path = staging.join(&manifest.files[1].relative_name);
        manifest.files[1].size_bytes += 1;
        assert_staged_rpm_error(staging, &manifest, "invalid staged artifact");
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        manifest.files[1].size_bytes = fs::metadata(&path)?.len();
        assert_staged_rpm_error(staging, &manifest, "invalid staged artifact");
        fs::remove_dir(&path)?;
        fs::write(path, [])?;
        manifest.files[1].size_bytes = 0;
        assert_staged_rpm_error(staging, &manifest, "read staged RPM header");
        Ok(())
    }

    fn rpm(name: &str) -> PackageBuilder {
        let mut builder = PackageBuilder::new(name, "1", "MIT", "noarch", "Bootstrap fixture");
        builder.using_config(
            BuildConfig::v4()
                .source_date(1_700_000_000)
                .compression(CompressionType::None),
        );
        builder
    }

    #[test]
    fn bootstrap_extracts_usrmerge_provider_before_consumers_without_reordering_scripts()
    -> Result<()> {
        let work = tempfile::tempdir()?;
        let root = work.path().join("root");
        let objects = work.path().join("objects");
        fs::create_dir(&root)?;
        fs::create_dir(&objects)?;
        let packages = [
            (
                "consumer",
                rpm("consumer")
                    .with_file_contents("libfoo", FileOptions::new("/lib64/libfoo.so"))?
                    .with_file_contents("first", FileOptions::new("/etc/bootstrap-order"))?
                    .build()?,
            ),
            (
                "second-consumer",
                rpm("second-consumer")
                    .with_file_contents("second", FileOptions::new("/etc/bootstrap-order"))?
                    .build()?,
            ),
            (
                "filesystem",
                rpm("filesystem")
                    .with_symlink(FileOptions::symlink("/lib64", "/usr/lib64"))?
                    .with_dir_entry(FileOptions::dir("/usr/lib64"))?
                    .build()?,
            ),
        ];
        let mut spec = spec();
        let inputs = spec.inputs.as_mut().expect("fixture has inputs");
        let mut dependencies = Vec::new();
        let mut offset = 1;
        for (id, (name, package)) in (2..).zip(packages) {
            let mut bytes = Vec::new();
            package.write(&mut bytes)?;
            fs::write(objects.join(format!("{id}.rpm")), &bytes)?;
            let size = bytes.len() as u64;
            inputs.objects.push(v1::Blob {
                id,
                disk_offset: offset,
                size_bytes: size,
                sha256: Sha256::digest(&bytes).to_vec(),
            });
            offset += size;
            dependencies.push(v1::Dependency {
                object_id: id,
                nevra: Some(v1::Nevra {
                    name: name.into(),
                    ..Default::default()
                }),
                flags: Some(v1::DependencyFlags {
                    preinstall: Some(true),
                    ..Default::default()
                }),
                origin: inputs.source_origin.clone(),
                ..Default::default()
            });
        }
        inputs.dependencies = Some(v1::DependencyList {
            entries: dependencies,
        });
        let spec = validate(&start(spec.encode_to_vec()), RUN, &profile(), offset)?;
        let cancellation = Cancellation::default();
        let order = bootstrap(
            &spec,
            &root,
            work.path(),
            &WorkerControl::new(&cancellation),
        )?;

        assert_eq!(fs::read_link(root.join("lib64"))?, Path::new("usr/lib64"));
        assert_eq!(fs::read(root.join("usr/lib64/libfoo.so"))?, b"libfoo");
        assert_eq!(fs::read(root.join("etc/bootstrap-order"))?, b"second");
        assert_eq!(spec.bootstrap().runscripts, [2, 3, 4]);
        assert_eq!(order.payloads, [0, 1, 2]);
        assert_eq!(order.transaction, [0, 1, 2]);
        Ok(())
    }

    #[test]
    fn unmet_report_preserves_native_expressions_and_excludes_satisfied_requirements()
    -> anyhow::Result<()> {
        let declared = BTreeSet::from(["(foo >= 2 or bar)".into(), "already-installed".into()]);
        let stderr = b"error: Failed build dependencies:\n\t(foo >= 2 or bar) is needed by p-1-1.x86_64\n\tspurious is needed by p-1-1.x86_64\n";
        assert_eq!(
            super::parse_unmet(stderr, &declared)?,
            ["(foo >= 2 or bar)"]
        );
        Ok(())
    }

    #[test]
    fn rpm_warnings_only_fail_install_when_a_scriptlet_failed() {
        let ordinary = "warning: /etc/example saved as /etc/example.rpmnew";
        let failed = "warning: %post(example-1-1.x86_64) scriptlet failed, exit status 1";
        assert_eq!(super::scriptlet_failure(ordinary), None);
        assert_eq!(
            super::scriptlet_failure(&format!("{ordinary}\n{failed}\n")),
            Some(failed)
        );
    }
}
