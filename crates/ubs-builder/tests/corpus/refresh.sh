#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

corpus=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
engine=${CONTAINER_ENGINE:-docker}
leap=registry.opensuse.org/opensuse/leap@sha256:613e8f412410c9e4ea2b11da08ecb27d8e87a05d7fb5d3805ba1366a469075f3
euler=docker.io/openeuler/openeuler@sha256:7de2fe71bbb610771775959ed3e9101f8b6c4b39dde66597d87a22d524e3678f
leap_repo=https://download.opensuse.org/distribution/leap/16.0/repo/oss/x86_64
euler_repo=https://repo.openeuler.org/openEuler-24.03-LTS-SP4/OS/x86_64

out=$(mktemp -d "$corpus/.refresh.XXXXXX")
trap 'rm -rf -- "$out"' EXIT
mkdir -- "$out/leap" "$out/euler"

# Effective OBS openSUSE:Leap:16.0/standard spec config on x86_64.
# Keep the groups aligned with their upstream directives (see PROVENANCE.md).
leap_preinstall=(
    liblua5_4-5 aaa_base filesystem attr bash bash-sh coreutils diffutils
    fillup glibc grep pam permissions rpm sed tar libbz2-1 libgcc_s1 libncurses6
    libreadline8 libz1 libselinux1 libgcrypt20 libgpg-error0 liblzma5 libcap2
    libacl1 libattr1 libpopt0 libelf1 libzstd1 libpcre2-8-0 libeconf0 libjitterentropy3
)
leap_vminstall=(
    util-linux libmount1 perl-base libdb-4_8 libblkid1 libuuid1 libsmartcols1
    libcrypt1 kernel-obs-build
)
leap_support=(
    perl build-mkbaselibs compat-usrmerge-build brp-check-suse post-build-checks
    rpmlint-mini python-rpm-macros build-compare rpmlint-strict
)

# The pinned upstream Mock SP4 template's chroot_setup_cmd, not an OBS prjconf.
euler_setup=(
    tar gcc-c++ openEuler-rpm-config openEuler-release which xz sed make bzip2 gzip
    gcc coreutils unzip diffutils cpio bash gawk rpm-build info patch util-linux
    findutils grep
)

# Resolve from empty install roots; the image RPM databases must not satisfy
# dependencies. Emit URL paths from these repos' package layouts.
# shellcheck disable=SC2016
"$engine" run --rm --platform linux/amd64 -v "$out/leap:/out:Z" "$leap" \
    bash -euc '
        repo=$1
        shift
        mkdir -p /tmp/root /tmp/repos /tmp/services
        z=(zypper --non-interactive --root /tmp/root --reposd-dir /tmp/repos \
            --servicesd-dir /tmp/services --pkg-cache-dir /out/rpms)
        "${z[@]}" addrepo "$repo" release
        "${z[@]}" --gpg-auto-import-keys refresh
        "${z[@]}" install --no-recommends --download-only "$@"
        shopt -s globstar nullglob
        rpms=(/out/rpms/**/*.rpm)
        ((${#rpms[@]} > 0))
        for rpm in "${rpms[@]}"; do
            arch=$(rpm -qp --qf "%{ARCH}" "$rpm")
            digest=$(sha256sum "$rpm")
            printf "%s full leap bootstrap %s/%s\n" "${digest%% *}" "$arch" "${rpm##*/}"
        done > /out/rows
    ' -- "$leap_repo" "${leap_preinstall[@]}" "${leap_vminstall[@]}" "${leap_support[@]}"

# shellcheck disable=SC2016
"$engine" run --rm --platform linux/amd64 -v "$out/euler:/out:Z" "$euler" \
    bash -euc '
        repo=$1
        shift
        mkdir -p /out/rpms
        dnf --installroot=/tmp/root --releasever=24.03LTS_SP4 \
            --setopt=reposdir=/dev/null --setopt=install_weak_deps=False \
            --repofrompath=OS,"$repo" --setopt=OS.gpgkey="$repo/RPM-GPG-KEY-openEuler" \
            --assumeyes install --downloadonly --downloaddir=/out/rpms "$@"
        shopt -s nullglob
        rpms=(/out/rpms/*.rpm)
        ((${#rpms[@]} > 0))
        for rpm in "${rpms[@]}"; do
            digest=$(sha256sum "$rpm")
            printf "%s full euler bootstrap OS/x86_64/Packages/%s\n" "${digest%% *}" "${rpm##*/}"
        done > /out/rows
    ' -- "$euler_repo" "${euler_setup[@]}"

{
    printf '# SHA256 set distro role relative-url\n'
    LC_ALL=C sort -k3,3 -k5,5 "$out/leap/rows" "$out/euler/rows"
} > "$out/full.lock"
mv -- "$out/full.lock" "$corpus/full.lock"
