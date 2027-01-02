#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
recipes=$here/recipes
export LC_ALL=C TZ=UTC

die() { printf '%s\n' "$*" >&2; exit 1; }

runtime() {
    local candidate
    for candidate in ${CONTAINER_ENGINE:-podman docker}; do
        [[ $candidate == podman || $candidate == docker ]] || die "unsupported container engine: $candidate"
        if command -v "$candidate" >/dev/null && "$candidate" info >/dev/null 2>&1; then
            printf '%s\n' "$candidate"; return
        fi
    done
    die 'no working Podman or Docker runtime'
}

empty_dir() {
    mkdir -p -- "$1"
    [[ -z $(find "$1" -mindepth 1 -maxdepth 1 -print -quit) ]] || die "not empty: $1"
    (cd -- "$1" && pwd)
}

case "${1:-}" in
    source|build)
        [[ $# == 4 || ( $1 == source && $# == 5 ) ]] || die "expected $1 FORMAT VARIANT OUT [forward|reverse]"
        action=$1 format=$2 variant=$3 out=$(empty_dir "$4") order=${5:-forward}
        ;;
    build-many)
        [[ $# -ge 4 ]] || die 'expected build-many FORMAT OUT VARIANT...'
        action=$1 format=$2 out=$(empty_dir "$3")
        shift 3
        variants=("$@")
        ;;
    sign)
        [[ $# == 4 && $2 == arch ]] || die 'expected sign arch INPUT OUT'
        action=$1 format=$2 input=$(cd -- "$3" && pwd) out=$(empty_dir "$4")
        ;;
    *) die 'usage: materialize.sh {source FORMAT VARIANT OUT [forward|reverse]|build FORMAT VARIANT OUT|build-many FORMAT OUT VARIANT...|sign arch INPUT OUT}' ;;
esac

case "$format" in
    rpm) image_key=leap ;;
    deb) image_key=debian ;;
    arch) image_key=arch ;;
    apk) image_key=alpine ;;
    *) die "unknown format: $format" ;;
esac

container() {
    local engine image
    engine=$(runtime)
    image=$(sed -nE "s/^${image_key} = \"([^\"]+)\"$/\\1/p" "$here/../images.toml")
    [[ $image =~ @sha256:[0-9a-f]{64}$ ]] || die "missing pinned image: $image_key"
    "$engine" run --rm --pull=never --security-opt=label=disable \
        -v "$1:/input:ro" -v "$out:/out" -v "$recipes/container-build.sh:/driver:ro" \
        "$image" /bin/sh /driver "$action" "$format" "${variant:-base}"
}

if [[ $action == sign ]]; then
    container "$input"
    exit
fi

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
chmod 755 "$work"
name=ubs-denoise-probe

render() {
    sed -e "s/@VERSION@/$version/g" -e "s/@MODE@/$mode/g" -e "s/@LINK@/$link/g" \
        -e "s/@SCRIPT@/$script/g" -e "s/@SPLIT@/$split/g" -e "s/@DEBUG@/$debug/g" \
        -e "s/@SPLIT_NAME@/$split_name/g" -e "s/@ARCH_SCRIPT@/$arch_install/g" \
        -e "s/@ARCH_DEBUG@/$arch_debug/g" -e "s/@APK_SPLIT@/$apk_split/g" \
        -e "s/@APK_SCRIPT@/$apk_install/g" -e "s/@APK_DEBUG@/$apk_debug/g" "$1"
}

stage_sources() {
local variant=$1 stage=$2
local version=1.0 mode=644 link=default script=0 split=0 debug=0
local split_name='' arch_install='' apk_install='' apk_split='' apk_debug='' arch_debug='!debug'
local file extra
case "$variant" in
    base) ;;
    mode) mode=600 ;;
    link) link=alternate ;;
    script)
        script=1
        arch_install='install=post.install'
        apk_install=$name.post-install
        ;;
    split) split=1; split_name=$name-extra; apk_split="\$pkgname-extra" ;;
    debug) debug=1; arch_debug=debug; apk_debug="\$pkgname-dbg" ;;
    version) version=2.0 ;;
    signed) [[ $format == arch && $action != source ]] || die 'signed build is only supported for Arch' ;;
    *) die "unknown variant: $variant" ;;
esac
mkdir "$stage"

local -a sources=(Makefile probe.c message.c install-probe probe.txt)
for file in "${sources[@]}"; do cp -- "$recipes/$file" "$stage/"; done
case "$format" in
    rpm)
        render "$recipes/rpm/$name.spec" >"$stage/$name.spec"
        ;;
    deb)
        mkdir -p "$stage/debian/source"
        printf '%s\n' '3.0 (native)' >"$stage/debian/source/format"
        cp "$recipes/debian/control" "$stage/debian/control"
        render "$recipes/debian/changelog" >"$stage/debian/changelog"
        render "$recipes/debian/rules" >"$stage/debian/rules"
        chmod 755 "$stage/debian/rules"
        if (( script )); then cp "$recipes/postinst" "$stage/debian/postinst"; fi
        for extra in "$split:extra" "$debug:debug"; do
            if [[ $extra == 1:* ]]; then
                printf '\nPackage: %s-%s\nArchitecture: any\nDescription: Optional UBS QA %s payload\n' \
                    "$name" "${extra#*:}" "${extra#*:}" >>"$stage/debian/control"
            fi
        done
        ;;
    arch)
        render "$recipes/arch/PKGBUILD" >"$stage/PKGBUILD"
        if (( script )); then cp "$recipes/arch/post.install" "$stage/"; fi
        (cd "$stage"; printf 'sha256sums=(\n'; sha256sum -- "${sources[@]}" |
            awk '{ print "\047" $1 "\047" }'; printf ')\n') >>"$stage/PKGBUILD"
        ;;
    apk)
        render "$recipes/alpine/APKBUILD" >"$stage/APKBUILD"
        if (( script )); then cp "$recipes/postinst" "$stage/$apk_install"; fi
        (cd "$stage"; printf 'sha512sums="\n'; sha512sum -- "${sources[@]}"; printf '"\n') >>"$stage/APKBUILD"
        ;;
esac

# A native .dsc needs a paired source tar. Fixed source mtimes keep its bytes
# independent of when the harness materialized it.
find "$stage" -exec touch -h -d @1767225600 -- {} +
}

if [[ $action == build-many ]]; then
    mkdir "$work/variants"
    for variant in "${variants[@]}"; do
        stage_sources "$variant" "$work/variants/$variant"
    done
    container "$work/variants"
    exit
fi

stage=$work/source
stage_sources "$variant" "$stage"
if [[ $action == build ]]; then
    container "$stage"
    exit
fi
if [[ $format == deb ]]; then
    command -v dpkg-source >/dev/null || die 'dpkg-source is required to materialize local Debian sources'
    version=1.0
    if [[ $variant == version ]]; then version=2.0; fi
    (cd "$work"; mv source "$name-$version"; SOURCE_DATE_EPOCH=1767225600 dpkg-source -b "$name-$version")
    stage=$work/inputs
    mkdir "$stage"
    mv "$work"/*.dsc "$work"/*.tar.* "$stage/"
    touch -d @1767225600 -- "$stage"/*
fi

case "$order" in forward|reverse) ;; *) die "unknown order: $order" ;; esac
files=("$stage"/*)
if [[ $order == reverse ]]; then
    for ((index=${#files[@]}-1; index>=0; index--)); do
        cp -p -- "${files[index]}" "$out/"
        printf 'created %s\n' "${files[index]##*/}"
    done
else
    for file in "${files[@]}"; do cp -p -- "$file" "$out/"; printf 'created %s\n' "${file##*/}"; done
fi
