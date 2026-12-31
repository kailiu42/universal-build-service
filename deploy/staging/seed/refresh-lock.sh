#!/usr/bin/env bash
set -euo pipefail

seed=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
qa=$(cd -- "$seed/../../../crates/ubs-qa/e2e" && pwd)
oracle=$seed/../../../crates/ubs-buildrecipe/oracle/concatconfigs.pl
recipe=$(cd -- "$seed/../../worker/kernel-obs-build/rpm" && pwd)
image=$(sed -n 's/^leap = "\(.*\)"$/\1/p' "$qa/images.toml")
engine=${CONTAINER_ENGINE:-docker}
out=$(mktemp -d "$seed/.refresh-lock.XXXXXXXX")
trap 'rm -rf -- "$out"' EXIT

slfo=SUSE:SLFO:1.2
backports=openSUSE:Backports:SLE-16.0
bootstrap=UBS:Bootstrap
leap=openSUSE:Leap:16.0
mkdir -- "$out/config"
for project in "$slfo" "$backports" "$leap"; do
    curl --disable --fail --silent --show-error --proto '=https' \
        "https://api.opensuse.org/public/source/$project/_config" \
        --output "$out/config/$project.conf"
    [[ -s "$out/config/$project.conf" ]]
done

append_native_rpm_config() {
    # Both upstream configs prefer mini providers. Add this after each project's
    # own directives so Leap cannot reintroduce the Bootstrap exclusions.
    cat >> "$1" <<'CONFIG'

# The worker validates the complete RPM transaction. SLFO's mini providers
# intentionally have requirements that OBS ignores but RPM cannot satisfy.
Prefer: !envsubst-mini !gettext-runtime-mini !gettext-tools-mini !krb5-mini
Prefer: !libsystemd0-mini !libudev-mini1 !systemd-mini !systemd-mini-container !udev-mini
Prefer: envsubst gettext-runtime gettext-tools krb5 libsystemd0 libudev1 systemd udev
Ignore: !systemd:kbd !systemd:dbus-1 !systemd:pam-config !systemd:systemd-presets-branding
# Supply dependencies omitted by the distribution's OBS build-cycle rules.
Required: ALP-dummy-release dbus-1 info polkit
# The kernel recipe ignores the package names, but rpm-build still needs
# gettext. Select the native RPM capabilities for this x86_64 build root.
Required: gettext-runtime(x86-64) gettext-tools(x86-64)
CONFIG
}

# Leap's config already has the non-boot VM packages and VM filesystem
# settings. Keep those in Leap rather than inheriting them in Bootstrap.
sed -i -E '/^[[:blank:]]*VMinstall:/Id; /^[[:blank:]]*BuildFlags:[[:blank:]]+vmfs(type|options):/Id' \
    "$out/config/$slfo.conf"
perl -i -pe '
    if (/^\h*VMinstall:/i) {
        s/\h+!?kernel-obs-build(?=\s|$)//g;
        $_ = "" if /^\h*VMinstall:\s*$/i;
    }
' "$out/config/$leap.conf"
printf '\n' >> "$out/config/$leap.conf"
cat "$recipe/consumer.prjconf" >> "$out/config/$leap.conf"
cp -- "$recipe/bootstrap.prjconf" "$out/config/$bootstrap.conf"
append_native_rpm_config "$out/config/$bootstrap.conf"
append_native_rpm_config "$out/config/$leap.conf"

effective_config() {
    local name=$1 target=$2 path
    shift 2
    {
        printf '%s\n' "$target/standard" build.opensuse.org https://download.opensuse.org/repositories \
            "$target/standard"
        for path; do
            printf '%s/standard\n' "$path"
        done
    } > "$out/config/case"
    perl "$oracle" "$out/config" > "$out/$name.prjconf"
}

effective_config bootstrap "$bootstrap" "$slfo"
effective_config leap "$leap" "$bootstrap" "$backports" "$slfo"

# During refresh there is no locally produced boot RPM yet. Remove only this
# VMinstall entry for offline expansion; leave the generated Leap config intact.
mv -- "$out/config/$leap.conf" "$out/leap-config.prjconf"
cp -- "$out/leap-config.prjconf" "$out/config/$leap.conf"
printf '\nVMinstall: !kernel-obs-build\n' >> "$out/config/$leap.conf"
effective_config leap-offline "$leap" "$bootstrap" "$backports" "$slfo"

# Expand the setup script in the container, not in the caller's shell.
# shellcheck disable=SC2016
"$engine" run --rm --platform linux/amd64 \
    -v "$seed:/seed:ro" -v "$recipe:/recipe:ro" \
    -v "$qa/fixtures/base/keys:/keys:ro" -v "$out:/out:rw" \
    "$image" bash -euc '
        rpmkeys --import /keys/*.asc
        mkdir -p /tmp/repos /tmp/services
        zypp=(zypper --non-interactive --reposd-dir /tmp/repos --servicesd-dir /tmp/services)
        "${zypp[@]}" addrepo https://downloadcontentcdn.opensuse.org/distribution/leap/16.0/repo/oss/x86_64/ leap
        "${zypp[@]}" refresh
        "${zypp[@]}" install --no-recommends \
            build cpio libsolv-tools perl-IO-Compress perl-JSON-XS perl-libwww-perl perl-XML-Parser zstd
        rpm -q build libsolv-tools >&2
        exec perl -I /usr/lib/build /seed/refresh-lock.pl /out /recipe/kernel-obs-build.spec
    '

mv -- "$out/config/$slfo.conf" "$seed/slfo.prjconf"
mv -- "$out/config/$backports.conf" "$seed/backports.prjconf"
mv -- "$out/config/$bootstrap.conf" "$seed/bootstrap.prjconf"
mv -- "$out/leap-config.prjconf" "$seed/prjconf"
mv -- "$out/base.lock" "$out/sources.lock" "$seed/"
