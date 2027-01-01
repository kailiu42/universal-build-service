// SPDX-License-Identifier: GPL-2.0-or-later
//! Offline native Arch acceptance for GNU which 2.26-1, split packages and
//! signed zlib 1:1.4-1. Run as a rootless Podman user with the capped reflink
//! mounts described in `local_root.rs`. To prepare the cache, run from the
//! repository root with `UBS_ARCH_FIXTURE` set to a cache directory:
//!
//! ```sh
//! set -eu
//! bash crates/ubs-builder/tests/fixtures/arch_signed/prepare.sh "$UBS_ARCH_FIXTURE"
//! curl -fsSL https://gitlab.archlinux.org/archlinux/packaging/packages/which/-/raw/2.26-1/PKGBUILD \
//!   -o "$UBS_ARCH_FIXTURE/PKGBUILD"
//! curl -fsSL https://ftp.gnu.org/gnu/which/which-2.26.tar.gz \
//!   -o "$UBS_ARCH_FIXTURE/which-2.26.tar.gz"
//! cargo test -p ubs-builder --test local_root native_arch:: -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The `native_arch::builds_signed_zlib_offline` filter only needs the setup
//! script, not the separate GNU which downloads.
//!
//! To use another already loaded x86_64 Linux tooling image with `mount`,
//! `setpriv`, and `chroot`, set `UBS_ARCH_TOOL_IMAGE` to its immutable image
//! ID or digest. Set `UBS_ARCH_INSTALL_IMAGE` to override the preloaded Arch
//! install image. To exercise the native tools without claiming COW or a
//! dedicated quota, set `UBS_ARCH_COPY_ROOTS=1` and create the three root
//! directories on a writable tmpfs with `exec`. No downloads occur in the tests.

use super::{
    ARCH, Command, Dependency, File, Harness, ID_MAP, InputObject, InstallFlags, LocalBudget,
    LocalProfile, LocalRun, Podman, PublicInputs, PublicOrigin, REPLAY_SOURCE_MTIMES, Root,
    RootIdentity, Session, ShellExit, Source, TerminalAction, archive_metadata,
    assert_native_build_date, assert_reproducibility, bind, budget, checked, log_tail,
    metadata_field, podman_unshare, relocate_sources, required_path, source_bytes, terminal,
    unix_seconds,
};
use anyhow::{Context as _, Result, bail, ensure};
use sha2::{Digest as _, Sha256};
use std::{
    env, fs,
    io::Read as _,
    path::{Path, PathBuf},
};
use tempfile::{TempDir, tempdir};
use ubs_builder::local::{LocalBuildPolicy, VerifiedOutputs};

const QA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ubs-qa/e2e/fixtures/arch");
const LOCK: &str = include_str!("../../../ubs-qa/e2e/fixtures/arch/lock.tsv");
const BOOTSTRAP_FLAGS: &str =
    include_str!("../../../ubs-worker/tests/fixtures/multiformat/arch-packages.lock");
const QA_IMAGES: &str = include_str!("../../../ubs-qa/e2e/images.toml");
const WHICH: &str = "which-2.26-1-x86_64.pkg.tar.zst";
const WHICH_SRC: &str = "which-2.26-1.src.tar.gz";
const SIGNED_LOCK: &str = include_str!("../fixtures/arch_signed/inputs.tsv");
const ZLIB_FINGERPRINT: &str = "5ED46A6721D365587791E2AA783FCD8E58BCAFBA";
const ZLIB_SOURCE: &str = "zlib-1.4.tar.xz";
const ZLIB_SIGNATURE: &str = "zlib-1.4.tar.xz.asc";
const ZLIB_SRC: &str = "zlib-1:1.4-1.src.tar.gz";
const OTHER_KEY: &str = "3690C240CE51B4670D30AD1C38EE757D69184620.asc";
const WHICH_FILES: [(&str, u64, &str); 2] = [
    (
        "PKGBUILD",
        844,
        "27841a03e15cdbdb066c5a02299a98dbb3abf69bfe8a807d6efa7f84a49e960e",
    ),
    (
        "which-2.26.tar.gz",
        205_751,
        "758dc7d6fb44b9a2812a2884cacc6d19227dd3258d165357381a752cfa94f4b2",
    ),
];
const LIB: &str = "ubs-lib-1.0-1-x86_64.pkg.tar.zst";
const DATA: &str = "ubs-data-1.0-1-any.pkg.tar.zst";
const LIB_SRC: &str = "ubs-lib-1.0-1.src.tar.gz";
const SPLIT_FILES: [(&str, &str); 3] = [
    (
        "PKGBUILD",
        "3456a05307456c7e39428d2d0bc4239d198f90b9f18573139f1a77b91f1fbad9",
    ),
    (
        "ubs.c",
        "c95235d8c9631af734199991de9c86ff0b05eaf418f0cfa07768f964d8572311",
    ),
    (
        "ubs.h",
        "93ebd8bd4f8360fe474f589801503bade940d91f9cad3b6f6ffc2bdfa075784d",
    ),
];
const HOOK: &str = "ubs-failed-hook-1-1-any.pkg.tar.zst";
const HOOK_RECIPE: &[u8] = br#"pkgname=ubs-failed-hook
pkgver=1
pkgrel=1
pkgdesc='Local Arch acceptance: fail an actual libalpm hook'
arch=(any)
license=(MIT)

package() {
    install -dm755 "$pkgdir/usr/bin" "$pkgdir/usr/share/libalpm/hooks"
    printf '%s\n' '#!/bin/sh' 'printf "%s\n" ubs-failed-hook-ran' 'exit 42' \
        > "$pkgdir/usr/bin/ubs-failed-hook"
    chmod 755 "$pkgdir/usr/bin/ubs-failed-hook"
    cat > "$pkgdir/usr/share/libalpm/hooks/99-ubs-failed.hook" <<'HOOK'
[Trigger]
Type = Package
Operation = Install
Target = ubs-failed-hook

[Action]
Description = Running UBS failing transaction hook
When = PostTransaction
Exec = /usr/bin/ubs-failed-hook
HOOK
}
"#;

fn object(path: &Path, size: u64, digest: &str) -> Result<InputObject> {
    Ok(InputObject {
        file: File::open(path).with_context(|| format!("open fixture {}", path.display()))?,
        size_bytes: size,
        sha256: hex::decode(digest)?.as_slice().try_into()?,
    })
}

fn source(name: &str, object: InputObject) -> Source {
    Source {
        name: name.into(),
        md5: None,
        object,
    }
}

fn dependency(file: &str, object: InputObject, flags: InstallFlags) -> Result<Dependency> {
    let stem = file
        .strip_suffix(".pkg.tar.zst")
        .context("expected an Arch binary package")?;
    let (stem, arch) = stem
        .rsplit_once('-')
        .context("missing package architecture")?;
    let (stem, release) = stem.rsplit_once('-').context("missing pkgrel")?;
    let (name, version) = stem.rsplit_once('-').context("missing pkgver")?;
    let (epoch, version) = version
        .split_once(':')
        .map_or((None, version), |(epoch, version)| {
            (Some(epoch.into()), version)
        });
    Ok(Dependency {
        name: name.into(),
        epoch,
        version: Some(version.into()),
        release: Some(release.into()),
        arch: Some(arch.into()),
        binary: Some(file.into()),
        hdrmd5: None,
        origin: PublicOrigin::default(),
        flags,
        object,
    })
}

fn inputs(fixture: &Path, package: &str, sources: Vec<Source>) -> Result<PublicInputs> {
    let flags = BOOTSTRAP_FLAGS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let file = fields.nth(2).context("incomplete Arch bootstrap lock")?;
            let flags = fields.nth(1).context("missing Arch bootstrap flags")?;
            Ok((file, flags))
        })
        .collect::<Result<std::collections::HashMap<_, _>>>()?;
    let mut dependencies = Vec::new();
    for line in LOCK
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let mut fields = line.split('\t');
        let (location, size, digest) = (
            fields.next().context("missing Arch package location")?,
            fields.next().context("missing Arch package size")?,
            fields.next().context("missing Arch package SHA-256")?,
        );
        let (_, file) = location
            .rsplit_once('/')
            .context("missing Arch package filename")?;
        // The client must start without any which binary, including the older snapshot copy.
        if file == "which-2.25-1-x86_64.pkg.tar.zst" {
            continue;
        }
        let mut install = InstallFlags::default();
        for flag in flags.get(file).copied().unwrap_or("-").split(',') {
            match flag {
                "preinstall" => install.preinstall = true,
                "vminstall" => install.vminstall = true,
                "-" => {}
                _ => bail!("unexpected Arch bootstrap flag: {flag}"),
            }
        }
        dependencies.push(dependency(
            file,
            object(&fixture.join(file), size.parse()?, digest)?,
            install,
        )?);
    }
    Ok(PublicInputs {
        local_id: format!("arch-{package}"),
        project: "Arch:20261201".into(),
        repository: "standard".into(),
        package: package.into(),
        flavor: None,
        architecture: ARCH.into(),
        recipe: "PKGBUILD".into(),
        config: None,
        sources,
        dependencies,
        runscripts: None,
    })
}

fn which_sources(fixture: &Path, include_tarball: bool) -> Result<Vec<Source>> {
    WHICH_FILES
        .iter()
        .take(if include_tarball {
            WHICH_FILES.len()
        } else {
            1
        })
        .map(|&(name, size, hash)| Ok(source(name, object(&fixture.join(name), size, hash)?)))
        .collect()
}

struct SignedFixture<'a> {
    kind: &'a str,
    name: &'a str,
    size: u64,
    digest: &'a str,
}

impl<'a> SignedFixture<'a> {
    fn entries() -> impl Iterator<Item = Result<Self>> {
        SIGNED_LOCK
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let mut fields = line.split('\t');
                Ok(Self {
                    kind: fields.next().context("missing signed fixture kind")?,
                    name: fields.next().context("missing signed fixture filename")?,
                    size: fields
                        .next()
                        .context("missing signed fixture size")?
                        .parse()?,
                    digest: fields.next().context("missing signed fixture SHA-256")?,
                })
            })
    }

    fn object(&self, fixture: &Path) -> Result<InputObject> {
        object(&fixture.join(self.name), self.size, self.digest)
    }
}

#[derive(Clone, Copy, Debug)]
enum ZlibCase {
    Signed,
    NoKey,
    BadSignature,
    WrongKey,
    ExtraPrimaryKey,
}

fn signed_zlib_run(test: &Setup, case: ZlibCase) -> Result<LocalRun> {
    let key_name = format!("{ZLIB_FINGERPRINT}.asc");
    let mut sources = Vec::new();
    let mut extra = Vec::new();
    for entry in SignedFixture::entries() {
        let entry = entry?;
        match (entry.kind, entry.name) {
            ("package", name) => extra.push(dependency(
                name,
                entry.object(&test.fixture)?,
                InstallFlags::default(),
            )?),
            ("extract", "zlib-PKGBUILD") => {
                sources.push(source("PKGBUILD", entry.object(&test.fixture)?));
            }
            ("download", ZLIB_SOURCE) => {
                sources.push(source(ZLIB_SOURCE, entry.object(&test.fixture)?));
            }
            ("download", ZLIB_SIGNATURE) if !matches!(case, ZlibCase::BadSignature) => {
                sources.push(source(ZLIB_SIGNATURE, entry.object(&test.fixture)?));
            }
            // A real detached signature by the same signer, but for a different
            // release, keeps source checksums and key import out of this failure.
            ("download", "zlib-1.3.2.tar.xz.asc") if matches!(case, ZlibCase::BadSignature) => {
                sources.push(source(ZLIB_SIGNATURE, entry.object(&test.fixture)?));
            }
            ("extract", name)
                if name == key_name.as_str()
                    && matches!(case, ZlibCase::Signed | ZlibCase::BadSignature) =>
            {
                sources.push(source(&key_name, entry.object(&test.fixture)?));
            }
            ("download", OTHER_KEY) if matches!(case, ZlibCase::WrongKey) => {
                sources.push(source(&key_name, entry.object(&test.fixture)?));
            }
            _ => {}
        }
    }
    if matches!(case, ZlibCase::ExtraPrimaryKey) {
        let mut keys = fs::read(test.fixture.join(&key_name))?;
        keys.push(b'\n');
        File::open(test.fixture.join(OTHER_KEY))?.read_to_end(&mut keys)?;
        sources.push(source_bytes(&key_name, &keys)?);
    }
    let mut inputs = inputs(&test.fixture, "zlib", sources)?;
    inputs.dependencies.extend(extra);
    LocalRun::new(inputs, test.profile.clone(), test.budget)
}

fn split_sources() -> Result<Vec<Source>> {
    SPLIT_FILES
        .into_iter()
        .map(|(name, hash)| {
            let path = Path::new(QA).join("ubs-lib").join(name);
            Ok(source(name, object(&path, path.metadata()?.len(), hash)?))
        })
        .collect()
}

struct Setup {
    fixture: PathBuf,
    mounts: PathBuf,
    copy_roots: bool,
    budget: LocalBudget,
    profile: LocalProfile,
    install_image: String,
    staging: TempDir,
    harness: Harness<'static>,
}

fn pinned_image(setting: &str, default: &str) -> Result<String> {
    let image = env::var(setting).unwrap_or_else(|_| default.into());
    let digest = image
        .strip_prefix("sha256:")
        .or_else(|| image.rsplit_once("@sha256:").map(|(_, digest)| digest))
        .unwrap_or(&image);
    ensure!(
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{setting} must identify a preloaded image by digest or image ID"
    );
    Ok(image)
}

impl Setup {
    fn new() -> Result<Self> {
        ensure!(
            !rustix::process::geteuid().is_root(),
            "run with rootless Podman"
        );
        let fixture = required_path("UBS_ARCH_FIXTURE")?;
        let mounts = required_path("UBS_LOCAL_PODMAN_ROOTS")?;
        let copy_roots = env::var("UBS_ARCH_COPY_ROOTS").is_ok_and(|value| value == "1");
        let cap = rustix::fs::statvfs(&mounts)?;
        let bytes = cap
            .f_blocks
            .checked_mul(cap.f_frsize)
            .context("root capacity overflow")?;
        ensure!(
            bytes >= 2 << 30 && (copy_roots || bytes <= 16 << 30),
            "use a dedicated capped reflink filesystem (2–16 GiB), got {bytes} bytes"
        );
        if copy_roots {
            eprintln!("Arch copy mode: no copy-on-write or dedicated filesystem quota asserted");
        }
        let budget = LocalBudget {
            disk_bytes: bytes,
            root_bytes: bytes,
            ..budget(false)
        };
        let qa_image = QA_IMAGES
            .lines()
            .find_map(|line| line.strip_prefix("arch = \"")?.strip_suffix('"'))
            .context("missing QA Arch image digest")?;
        let image = pinned_image("UBS_ARCH_TOOL_IMAGE", qa_image)?;
        let install_image = pinned_image("UBS_ARCH_INSTALL_IMAGE", qa_image)?;
        let mapping = podman_unshare()
            .args(["cat", "/proc/self/uid_map", "/proc/self/gid_map"])
            .output()?;
        ensure!(
            mapping.status.success(),
            "could not read Podman UID/GID maps: {}",
            String::from_utf8_lossy(&mapping.stderr)
        );
        let mut mapping_id = Sha256::new();
        mapping_id.update(format!("{image}\0{ID_MAP}\0"));
        mapping_id.update(&mapping.stdout);
        let mut lock_id = Sha256::new();
        lock_id.update(LOCK);
        lock_id.update(BOOTSTRAP_FLAGS);
        let profile = LocalProfile::container(
            "arch-local-root-fixture".into(),
            "arch-2026-12-01".into(),
            lock_id.finalize().into(),
            ARCH.into(),
            mapping_id.finalize().into(),
        );
        let staging = tempdir()?;
        let runner = staging.path().join("runner");
        fs::copy(env!("CARGO_BIN_EXE_ubs-builder-runner"), &runner)?;
        let harness = Harness::Oci(Podman { runner, image });
        Ok(Self {
            fixture,
            mounts,
            copy_roots,
            budget,
            profile,
            install_image,
            staging,
            harness,
        })
    }

    fn run(&self, package: &str, sources: Vec<Source>, budget: LocalBudget) -> Result<LocalRun> {
        LocalRun::new(
            inputs(&self.fixture, package, sources)?,
            self.profile.clone(),
            budget,
        )
    }

    fn observe<T>(&mut self, f: impl FnOnce(Session<'_>) -> Result<T>) -> (Result<T>, Vec<u8>) {
        self.harness.observe(self.staging.path(), f)
    }

    fn baseline(&self) -> Result<Root> {
        Root::directory(&self.mounts.join("baseline"))
    }

    fn snapshot(&self, root: &Root, slot: &str) -> Result<Root> {
        let mount = self.mounts.join(slot);
        if !self.copy_roots {
            return root.snapshot(&mount);
        }
        let (Root::Directory(source), Root::Directory(target)) = (root, Root::directory(&mount)?)
        else {
            bail!("Arch copy mode needs directory roots");
        };
        checked(
            podman_unshare()
                .args(["cp", "-a", "--reflink=auto", "--"])
                .arg(source.0.path().join("."))
                .arg(target.0.path()),
        )?;
        Ok(Root::Directory(target))
    }

    fn assert_staging_empty(&self) -> Result<()> {
        for entry in fs::read_dir(self.staging.path())? {
            let entry = entry?;
            ensure!(
                entry.file_name() == "runner",
                "a rejected invocation left staged data at {}",
                entry.path().display()
            );
        }
        Ok(())
    }
}

fn require_failure<T>(
    (result, log): &(Result<T>, Vec<u8>),
    expected: &str,
    scenario: &str,
) -> Result<()> {
    let Err(error) = result else {
        bail!("{scenario} unexpectedly succeeded");
    };
    ensure!(
        format!("{error:#}").contains(expected) || String::from_utf8_lossy(log).contains(expected),
        "wrong failure for {scenario}: {error:#}\n{}",
        log_tail(log)
    );
    Ok(())
}

fn assert_outputs(outputs: &VerifiedOutputs, expected: &[&str]) -> Result<()> {
    for name in expected {
        ensure!(
            outputs.path().join(name).is_file(),
            "missing verified artifact {name}"
        );
    }
    Ok(())
}

fn offline_client() -> Command {
    let mut command = Command::new("timeout");
    command.args([
        "--kill-after=5s",
        "60s",
        "podman",
        "run",
        "--rm",
        "--pull=never",
        "--network=none",
        "--no-hosts",
        "--uidmap",
        ID_MAP,
        "--gidmap",
        ID_MAP,
        "--user=0:0",
        "--systemd=false",
        "--security-opt=no-new-privileges",
        "--entrypoint",
        "/usr/bin/bash",
    ]);
    command
}

fn install_which(image: &str, outputs: &VerifiedOutputs) -> Result<()> {
    let mut command = offline_client();
    bind(&mut command, outputs.path(), "/artifacts", "ro,private,Z")?;
    checked(command.args([image, "-ec", INSTALL_WHICH]))
}

const INSTALL_WHICH: &str = r#"
    set -o pipefail
    test ! -e /usr/bin/which
    export LC_ALL=C
    printf '[options]\nArchitecture = x86_64\nSigLevel = Never\n' >/tmp/ubs-pacman.conf
    /usr/bin/pacman --config /tmp/ubs-pacman.conf --noconfirm -U \
        /artifacts/which-2.26-1-x86_64.pkg.tar.zst
    test "$(/usr/bin/pacman -Q which)" = 'which 2.26-1'
    /usr/bin/which --version | grep -F 'GNU which v2.26'
    test "$(PATH=/usr/bin /usr/bin/which bash)" = /usr/bin/bash
"#;

fn assert_zlib_outputs(test: &Setup, outputs: &VerifiedOutputs) -> Result<()> {
    // LocalRun has already verified the manifest's main, split, debug, and
    // source roles. Check the version and payload of each declared binary too.
    let mut command = offline_client();
    bind(&mut command, outputs.path(), "/artifacts", "ro,private,Z")?;
    checked(command.args([test.install_image.as_str(), "-ec", INSPECT_ZLIB]))?;

    let key_name = format!("{ZLIB_FINGERPRINT}.asc");
    let key_path = Path::new("zlib").join("keys/pgp").join(&key_name);
    let source_archive = File::open(outputs.path().join(ZLIB_SRC))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(source_archive));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == key_path.as_path() {
            ensure!(
                entry.header().entry_type().is_file(),
                "archived PGP key must be a file"
            );
            let mut actual = Vec::new();
            entry.read_to_end(&mut actual)?;
            ensure!(
                actual == fs::read(test.fixture.join(key_name))?,
                "source archive did not preserve the supplied public key"
            );
            return Ok(());
        }
    }
    bail!("source archive missing {}", key_path.display())
}

const INSPECT_ZLIB: &str = r#"
    set -o pipefail
    for name in zlib zlib-static minizip zlib-debug; do
        package="/artifacts/$name-1:1.4-1-x86_64.pkg.tar.zst"
        info=$(bsdtar -xOf "$package" .PKGINFO)
        grep -Fx "pkgname = $name" <<< "$info"
        grep -Fx "pkgver = 1:1.4-1" <<< "$info"
        grep -Fx "arch = x86_64" <<< "$info"
    done
    bsdtar -tf /artifacts/zlib-1:1.4-1-x86_64.pkg.tar.zst | grep -Fx usr/lib/libz.so
    bsdtar -tf /artifacts/zlib-static-1:1.4-1-x86_64.pkg.tar.zst | grep -Fx usr/lib/libz.a
    bsdtar -tf /artifacts/minizip-1:1.4-1-x86_64.pkg.tar.zst | grep -Fx usr/lib/libminizip.so
"#;

#[test]
#[ignore = "requires rootless Podman, the pinned Arch roots and the signed zlib fixture"]
fn builds_signed_zlib_offline_and_rejects_invalid_trust() -> Result<()> {
    let mut test = Setup::new()?;
    let signed = signed_zlib_run(&test, ZlibCase::Signed)?;
    let baseline = test.baseline()?;
    let (installed, log) = test.observe(|session| signed.install(baseline.fresh(), session));
    let identity = installed
        .with_context(|| format!("install signed zlib build root:\n{}", log_tail(&log)))?
        .identity();
    let imported = format!("pgp_keys=imported fingerprints={ZLIB_FINGERPRINT}");
    let wrong_key = format!(
        "Arch PGP key file {ZLIB_FINGERPRINT}.asc does not contain exactly key {ZLIB_FINGERPRINT}"
    );
    for (case, diagnostic, import_log) in [
        (ZlibCase::Signed, None, Some(imported.as_str())),
        (
            ZlibCase::NoKey,
            Some("FAILED (unknown public key 783FCD8E58BCAFBA)"),
            Some("pgp_keys=none"),
        ),
        (
            ZlibCase::BadSignature,
            Some("FAILED (bad signature from public key 783FCD8E58BCAFBA)"),
            Some(imported.as_str()),
        ),
        (ZlibCase::WrongKey, Some(wrong_key.as_str()), None),
        (ZlibCase::ExtraPrimaryKey, Some(wrong_key.as_str()), None),
    ] {
        let variant;
        let run = if matches!(case, ZlibCase::Signed) {
            &signed
        } else {
            variant = signed_zlib_run(&test, case)?;
            &variant
        };
        let working = test.snapshot(&baseline, "working")?;
        let (result, log) = test.observe(|session| run.build(working.work(identity), session));
        let log_text = String::from_utf8_lossy(&log);
        if let Some(marker) = import_log {
            ensure!(
                log_text.lines().any(|line| line == marker),
                "{case:?} missing {marker}:\n{}",
                log_tail(&log)
            );
            eprintln!("{case:?}: {marker}");
        }
        if let Some(diagnostic) = diagnostic {
            let error = result.expect_err("an invalid signed fixture must not publish artifacts");
            ensure!(
                format!("{error:#}").contains("OUTCOME_RECIPE_FAILURE")
                    && log_text.contains(diagnostic),
                "{case:?}: expected RecipeFailure and {diagnostic}, got {error:#}:\n{}",
                log_tail(&log)
            );
            eprintln!("{case:?}: {diagnostic}");
        } else {
            let outputs =
                result.with_context(|| format!("build signed zlib:\n{}", log_tail(&log)))?;
            // makepkg writes the signature result in pieces to stderr, which
            // can be interleaved with stdout announcing source packaging.
            ensure!(
                log_text
                    .rsplit_once("Verifying source file signatures with gpg...")
                    .is_some_and(
                        |(_, summary)| summary.contains(ZLIB_SOURCE) && summary.contains("Passed")
                    ),
                "makepkg did not report a good signature:\n{}",
                log_tail(&log)
            );
            eprintln!("{case:?}: makepkg verified {ZLIB_SOURCE} (Passed)");
            assert_zlib_outputs(&test, &outputs)?;
        }
        test.assert_staging_empty()?;
    }
    Ok(())
}

const ARCH_TERMINAL: &[u8] = br#"test "$(id -u):$(id -g)" = 399:399 && test -t 0 && test -t 1 && test "$(stty size)" = '31 93' && test -f /ubs-build/arch-recipe/PKGBUILD && test ! -e /objects && test ! -e /ubs-builder-runner && test "$(getcap /usr/bin/newgidmap)" = '/usr/bin/newgidmap cap_setgid=ep' && awk '/^Cap(Prm|Eff):/ { if ($2 !~ /^0+$/) exit 1; count++ } END { if (count != 2) exit 1 }' /proc/self/status && awk -F: 'NR > 2 && $1 !~ /^[[:space:]]*lo$/ {exit 1}' /proc/net/dev
exit $?
"#;

fn assert_which_binary(outputs: &VerifiedOutputs) -> Result<u64> {
    let decoder = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
        File::open(outputs.path().join(WHICH))?,
        64 * 1024 * 1024,
    )?;
    let mut archive = tar::Archive::new(decoder);
    let mut info = String::new();
    let (mut pkgdate, mut builddate, mut executable_mtime) = (None, None, None);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let (metadata, arch_field, date) = match entry.path()?.to_str() {
            Some(".PKGINFO") => (".PKGINFO", "arch", &mut pkgdate),
            Some(".BUILDINFO") => (".BUILDINFO", "pkgarch", &mut builddate),
            Some("usr/bin/which") => {
                ensure!(
                    entry.header().entry_type().is_file(),
                    "which is not a regular file"
                );
                executable_mtime = Some(entry.header().mtime()?);
                continue;
            }
            _ => continue,
        };
        info.clear();
        entry.read_to_string(&mut info)?;
        for (field, expected) in [
            ("pkgname", "which"),
            ("pkgver", "2.26-1"),
            (arch_field, ARCH),
        ] {
            assert_eq!(
                metadata_field(&info, field)?,
                expected,
                "{metadata}: {field}"
            );
        }
        if metadata == ".BUILDINFO" {
            assert_eq!(metadata_field(&info, "startdir")?, "/ubs-build/arch-recipe");
            assert_eq!(metadata_field(&info, "builddir")?, "/ubs-build/arch-build");
        }
        let stamp = metadata_field(&info, "builddate")?.parse()?;
        assert_eq!(entry.header().mtime()?, stamp, "{metadata}: tar mtime");
        *date = Some(stamp);
    }
    let stamp = pkgdate.context("missing which .PKGINFO")?;
    assert_eq!(builddate.context("missing which .BUILDINFO")?, stamp);
    assert_eq!(
        executable_mtime.context("missing usr/bin/which")?,
        stamp,
        "usr/bin/which: tar mtime"
    );
    Ok(stamp)
}

fn exercise_which_terminal(
    test: &mut Setup,
    working: &Root,
    pristine: &Root,
    identity: RootIdentity,
) -> Result<()> {
    let (exit, transcript) = terminal(
        &mut test.harness,
        working.work(identity),
        &test.profile,
        test.budget,
        test.staging.path(),
        [
            (b"" as &[u8], TerminalAction::Resize),
            (b"", TerminalAction::Bytes(ARCH_TERMINAL)),
        ],
    )?;
    ensure!(
        exit == ShellExit::Code(0),
        "Arch work root or file-capability confinement changed:\n{}",
        log_tail(&transcript)
    );
    let (exit, transcript) = terminal(
        &mut test.harness,
        pristine.work(identity),
        &test.profile,
        test.budget,
        test.staging.path(),
        [(
            b"" as &[u8],
            TerminalAction::Bytes(b"test ! -e /ubs-build/arch-recipe/PKGBUILD\nexit $?\n"),
        )],
    )?;
    ensure!(
        exit == ShellExit::Code(0),
        "Arch build mutated its pristine sibling:\n{}",
        log_tail(&transcript)
    );
    Ok(())
}

fn replay_which(buildtime: Option<u64>) -> Result<()> {
    let mut test = Setup::new()?;
    for mtime in REPLAY_SOURCE_MTIMES {
        let attempt = tempdir()?;
        let input = relocate_sources(
            inputs(&test.fixture, "which", which_sources(&test.fixture, true)?)?,
            attempt.path(),
            mtime,
        )?;
        let run = LocalRun::new_with_policy(
            input,
            test.profile.clone(),
            test.budget,
            LocalBuildPolicy {
                buildtime,
                ..Default::default()
            },
        )?;
        let baseline = test.baseline()?;
        let (installed, log) = test.harness.observe(attempt.path(), |session| {
            run.install(baseline.fresh(), session)
        });
        let identity = installed
            .with_context(|| format!("install Arch root for mtime {mtime}:\n{}", log_tail(&log)))?
            .identity();
        let pristine = test.snapshot(&baseline, "pristine")?;
        let working = test.snapshot(&pristine, "working")?;
        let started = unix_seconds()?;
        let (outputs, log) = test.harness.observe(attempt.path(), |session| {
            run.build(working.work(identity), session)
        });
        let finished = unix_seconds()?;
        let outputs = outputs
            .with_context(|| format!("build GNU which for mtime {mtime}:\n{}", log_tail(&log)))?;
        assert_reproducibility(&log, "arch", attempt.path(), buildtime)?;
        assert_outputs(&outputs, &[WHICH, WHICH_SRC])?;
        let stamp = assert_which_binary(&outputs)?;
        if let Some(epoch) = buildtime {
            assert_eq!(
                stamp, epoch,
                "{WHICH}: makepkg did not adopt the frozen epoch"
            );
        } else {
            assert_native_build_date(WHICH, stamp, started, finished)?;
            exercise_which_terminal(&mut test, &working, &pristine, identity)?;
        }
        // makepkg normalizes binary package members, not the generated source
        // package members. Check the source identity without equating timestamps.
        let reader = flate2::read::GzDecoder::new(File::open(outputs.path().join(WHICH_SRC))?);
        let info = archive_metadata(reader, ".SRCINFO")?;
        for line in [
            "pkgbase = which",
            "pkgname = which",
            "pkgver = 2.26",
            "pkgrel = 1",
        ] {
            ensure!(
                info.lines().any(|entry| entry.trim() == line),
                "{WHICH_SRC}: .SRCINFO has no {line}"
            );
        }
        install_which(&test.install_image, &outputs)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires a capped reflink filesystem, rootless Podman and the pinned Arch which fixture"]
fn reproducibility_which_on_fresh_roots_and_installs_offline() -> Result<()> {
    replay_which(None)
}

#[test]
#[ignore = "requires a capped reflink filesystem, rootless Podman and the pinned Arch which fixture"]
fn reproducibility_which_with_frozen_epoch() -> Result<()> {
    replay_which(Some(super::REPLAY_EPOCH))
}

#[test]
#[ignore = "requires the pinned Arch roots and native makepkg/pacman for negative cases"]
fn rejects_missing_source_over_budget_outputs_and_failed_transaction_hook() -> Result<()> {
    use super::{CheckCase, fingerprint, source_bytes};

    let mut test = Setup::new()?;
    let budget = test.budget;
    let missing = test.run("which", which_sources(&test.fixture, false)?, budget)?;
    let limited = LocalRun::new_with_checks(
        inputs(&test.fixture, "ubs-lib", split_sources()?)?,
        test.profile.clone(),
        LocalBudget {
            max_output_files: 1,
            ..budget
        },
        Some(false),
        None,
    )?;
    let split = test.run("ubs-lib", split_sources()?, budget)?;
    let baseline = test.baseline()?;
    let (installed, log) = test.observe(|session| split.install(baseline.fresh(), session));
    let identity = installed
        .with_context(|| format!("install Arch root:\n{}", log_tail(&log)))?
        .identity();

    for case in CheckCase::ALL {
        let recipe = include_str!("../fixtures/recipe_checks/PKGBUILD")
            .replace("@CHECK_STATUS@", case.status());
        let run = case.run(
            inputs(
                &test.fixture,
                "ubs-recipe-check",
                vec![source_bytes("PKGBUILD", recipe.as_bytes())?],
            )?,
            test.profile.clone(),
            budget,
        )?;
        let working = test.snapshot(&baseline, "working")?;
        let (result, log) = test.observe(|session| run.build(working.work(identity), session));
        case.verify(
            result,
            &log,
            "ubs-arch-recipe-check-ran",
            &[
                "ubs-recipe-check-1-1-any.pkg.tar.zst",
                "ubs-recipe-check-1-1.src.tar.gz",
            ],
        )?;
        test.assert_staging_empty()?;
    }

    let undersized = test.run(
        "ubs-lib",
        split_sources()?,
        LocalBudget {
            disk_bytes: budget.disk_bytes - 4096,
            root_bytes: budget.root_bytes - 4096,
            ..budget
        },
    )?;
    let uncapped_root = test.baseline()?;
    require_failure(
        &test.observe(|session| undersized.install(uncapped_root.fresh(), session)),
        "OUTCOME_CAPACITY",
        "install on a filesystem larger than its grant",
    )?;
    drop(uncapped_root);
    test.assert_staging_empty()?;

    for (run, expected, scenario) in [
        (
            &missing,
            "missing Arch source file which-2.26.tar.gz",
            "build without a declared source",
        ),
        (
            &limited,
            "too many output artifacts",
            "build exceeding the output file budget",
        ),
    ] {
        let working = test.snapshot(&baseline, "working")?;
        require_failure(
            &test.observe(|session| run.build(working.work(identity), session)),
            expected,
            scenario,
        )?;
        test.assert_staging_empty()?;
    }
    let working = test.snapshot(&baseline, "working")?;
    let (outputs, log) = test.observe(|session| split.build(working.work(identity), session));
    let outputs =
        outputs.with_context(|| format!("build split Arch package:\n{}", log_tail(&log)))?;
    assert_outputs(&outputs, &[LIB, DATA, LIB_SRC])?;
    drop(outputs);
    drop(working);

    let recipe = tempfile::NamedTempFile::new()?;
    fs::write(recipe.path(), HOOK_RECIPE)?;
    let hook_recipe = source(
        "PKGBUILD",
        InputObject {
            file: recipe.reopen()?,
            size_bytes: u64::try_from(HOOK_RECIPE.len())?,
            sha256: Sha256::digest(HOOK_RECIPE).into(),
        },
    );
    let hook = LocalRun::new_with_checks(
        inputs(&test.fixture, "ubs-failed-hook", vec![hook_recipe])?,
        test.profile.clone(),
        budget,
        Some(true),
        None,
    )?;
    let working = test.snapshot(&baseline, "working")?;
    let (outputs, log) = test.observe(|session| hook.build(working.work(identity), session));
    let outputs =
        outputs.with_context(|| format!("build Arch hook package:\n{}", log_tail(&log)))?;
    let path = outputs.path().join(HOOK);
    let artifact = File::open(&path).context("missing verified hook package")?;
    let hook_object = InputObject {
        size_bytes: artifact.metadata()?.len(),
        sha256: fingerprint(&artifact)?,
        file: artifact,
    };
    let mut bad_inputs = inputs(&test.fixture, "which", which_sources(&test.fixture, false)?)?;
    bad_inputs
        .dependencies
        .push(dependency(HOOK, hook_object, InstallFlags::default())?);
    drop(outputs);
    drop(working);
    drop(baseline);
    let bad = LocalRun::new(bad_inputs, test.profile.clone(), budget)?;
    let bad_root = test.baseline()?;
    let bad_install = test.observe(|session| bad.install(bad_root.fresh(), session));
    require_failure(
        &bad_install,
        "command failed to execute correctly",
        "install with a failing hook",
    )?;
    ensure!(
        String::from_utf8_lossy(&bad_install.1).contains("ubs-failed-hook-ran"),
        "pacman failed before executing the test hook:\n{}",
        log_tail(&bad_install.1)
    );
    test.assert_staging_empty()?;
    Ok(())
}
