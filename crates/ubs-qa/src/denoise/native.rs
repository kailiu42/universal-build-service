// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::BTreeMap,
    fmt,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::diff::Format;

const IMAGES: &str = include_str!("../../e2e/images.toml");
const PROBE_OUTPUT: &str = "ubs-denoise-probe: ok";

#[derive(Clone, Copy)]
pub(super) enum Runtime {
    Podman,
    Docker,
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        })
    }
}

impl Runtime {
    pub(super) fn detect() -> Result<Self> {
        let override_engine = std::env::var("CONTAINER_ENGINE").ok();
        for runtime in [Self::Podman, Self::Docker] {
            let name = runtime.to_string();
            if override_engine.as_ref().is_some_and(|value| value != &name) {
                continue;
            }
            if Command::new(name)
                .arg("info")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
            {
                return Ok(runtime);
            }
        }
        anyhow::bail!("no working Podman or Docker runtime (CONTAINER_ENGINE can select one)")
    }

    pub(super) fn probe(self, format: Format, artifacts: &Path) -> Result<(String, Command)> {
        let key = match format {
            Format::Rpm => "leap",
            Format::Deb => "debian",
            Format::Arch => "arch",
            Format::Apk => "alpine",
        };
        let images: BTreeMap<String, String> = toml::from_str(IMAGES)?;
        let image = images
            .get(key)
            .with_context(|| format!("missing pinned {key} image"))?;
        let artifacts = artifacts.to_str().context("non-UTF-8 artifact directory")?;
        ensure!(
            !artifacts.contains(':'),
            "artifact directory contains a mount separator"
        );
        let mut command = Command::new(self.to_string());
        command
            .args([
                "run",
                "--rm",
                "--pull=never",
                "--network=none",
                "--security-opt=label=disable",
                "-v",
            ])
            .arg(format!("{artifacts}:/packages:ro"))
            .args([
                image.as_str(),
                "/bin/sh",
                "-ec",
                PROBE,
                "native-probe",
                format.name(),
            ]);
        Ok((image.clone(), command))
    }
}

#[derive(Default, Serialize)]
pub(super) struct Observation {
    pub image: String,
    pub installed_output: String,
    pub fields: BTreeMap<String, Vec<String>>,
}

pub(super) fn parse(image: String, stdout: &[u8]) -> Result<Observation> {
    let text = std::str::from_utf8(stdout).context("native probe produced non-UTF-8 output")?;
    let mut observation = Observation {
        image,
        ..Observation::default()
    };
    let mut fields = None;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("DENOISE_ARTIFACT ") {
            fields = Some(observation.fields.entry(name.to_owned()).or_default());
        } else if line == "DENOISE_END_ARTIFACT" {
            fields = None;
        } else if let Some(out) = line.strip_prefix("DENOISE_INSTALLED ") {
            observation.installed_output = out.to_owned();
        } else if let Some(fields) = &mut fields {
            fields.push(line.to_owned());
        }
    }
    ensure!(
        !observation.fields.is_empty(),
        "native probe did not inspect any binaries"
    );
    ensure!(
        observation.installed_output == PROBE_OUTPUT,
        "installed fixture did not produce {PROBE_OUTPUT:?}"
    );
    Ok(observation)
}

const PROBE: &str = r#"
export LC_ALL=C TZ=UTC
format=$1
case "$format" in
    rpm) set -- /packages/*.rpm ;;
    deb) set -- /packages/*.deb ;;
    arch) set -- /packages/*.pkg.tar.* ;;
    apk) set -- /packages/*.apk ;;
esac
main=
for file do
    test -f "$file" || continue
    case "$file" in *.src.rpm|*.nosrc.rpm|*.sig) continue ;; esac
    printf 'DENOISE_ARTIFACT %s\n' "${file##*/}"
    case "$format" in
        rpm)
            name=$(rpm -qp --qf '%{NAME}' "$file")
            rpm -qp --qf 'NAME=%{NAME}\nEPOCH=%{EPOCHNUM}\nVERSION=%{VERSION}\nRELEASE=%{RELEASE}\nARCH=%{ARCH}\nBUILDTIME=%{BUILDTIME}\nBUILDHOST=%{BUILDHOST}\nSOURCERPM=%{SOURCERPM}\n' "$file"
            status=0
            rpm -K "$file" || status=$?
            printf 'rpm -K status=%s\n' "$status"
            rpm -K --nosignature "$file"
            ;;
        deb)
            name=$(dpkg-deb -f "$file" Package)
            dpkg-deb -f "$file"
            dpkg-deb -c "$file"
            ;;
        arch)
            meta=$(bsdtar -xOf "$file" .PKGINFO)
            name=$(printf '%s\n' "$meta" | sed -n 's/^pkgname = //p')
            printf '%s\n' "$meta"
            ;;
        apk)
            meta=$(tar -xzOf "$file" .PKGINFO)
            name=$(printf '%s\n' "$meta" | sed -n 's/^pkgname = //p')
            printf '%s\n' "$meta"
            ;;
    esac
    printf 'DENOISE_END_ARTIFACT\n'
    if [ "$name" = ubs-denoise-probe ]; then
        test -z "$main" || { echo 'multiple main fixture binaries' >&2; exit 1; }
        main=$file
    fi
done
test -n "$main" || { echo 'no native ubs-denoise-probe binary' >&2; exit 1; }
case "$format" in
    rpm)
        mkdir /tmp/denoise-rpm
        zypper --non-interactive --reposd-dir /tmp/denoise-rpm --no-refresh \
            install --no-recommends --allow-unsigned-rpm "$main"
        ;;
    deb)
        mkdir /tmp/denoise-apt
        : > /tmp/denoise-apt/sources.list
        apt-get -y -o Dpkg::Use-Pty=0 -o Dir::Etc::sourcelist=/tmp/denoise-apt/sources.list \
            -o Dir::Etc::sourceparts=/tmp/denoise-apt install "$main"
        ;;
    arch)
        printf '[options]\nArchitecture = auto\nLocalFileSigLevel = Never\n' >/tmp/denoise-pacman.conf
        pacman --config /tmp/denoise-pacman.conf --noconfirm -U "$main"
        ;;
    apk) apk --no-network add --allow-untrusted "$main" ;;
esac
output=$(/usr/bin/ubs-denoise-probe)
printf 'DENOISE_INSTALLED %s\n' "$output"
test "$output" = 'ubs-denoise-probe: ok'
"#;
