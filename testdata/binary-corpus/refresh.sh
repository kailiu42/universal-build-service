#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
mode=${1:---refresh}
manifest_header=$'file\tformat\tdistro\tlicense\tsha256\tname\tepoch\tversion\trelease\tarch\tsource\tpayload\tfeatures'
sources_header=$'file\turl\tupstream_sha256\tmember'
lock_header=$'file\tformat\tdistro\tlicense\tsha256\turl'
separator=$'\x1f' # Bash treats tabs as whitespace and would collapse empty fields.

die() { printf '%s\n' "$*" >&2; exit 1; }

case "$mode" in
    --check|--refresh)
        (($# <= 1)) || die "usage: $0 [--check | --full [output-dir]]"
        target=$root
        ;;
    --full)
        (($# <= 2)) || die "usage: $0 [--check | --full [output-dir]]"
        target=${2:-${UBS_BINARY_CORPUS_DIR:-}}
        [[ -n $target ]] || die "--full requires an output directory or UBS_BINARY_CORPUS_DIR"
        target=$(realpath -m -- "$target")
        case "$target" in "$root"|"$root"/*) die "--full requires an output directory outside the curated corpus";; esac
        ;;
    *) die "usage: $0 [--check | --full [output-dir]]";;
esac

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

verified() {
    local file=$1 expected=$2 actual
    [[ $expected =~ ^[a-f0-9]{64}$ && -f $file ]] || return 1
    actual=$(sha256sum < "$file") || return 1
    [[ ${actual%% *} == "$expected" ]]
}

require_hash() {
    verified "$1" "$2" || die "missing file or SHA-256 mismatch: $1 (expected $2)"
}

download() {
    local url=$1 destination=$2
    [[ $url == https://* ]] || die "expected a pinned HTTPS URL: $url"
    printf 'Downloading %s\n' "$url" >&2
    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --retry 2 --connect-timeout 15 --max-time 120 --output "$destination" -- "$url"
}

materialize() {
    local file=$1 sha=$2 url=$3 upstream_sha=${4:-} member=${5:-}
    if [[ $mode != --refresh && -z ${6:-} ]]; then
        require_hash "$root/$file" "$sha"
        if [[ $mode == --full ]] && ! verified "$target/$file" "$sha"; then
            mkdir -p -- "$(dirname -- "$target/$file")"
            cp -- "$root/$file" "$target/$file"
        fi
    elif ! verified "$target/$file" "$sha"; then
        if [[ -n $member ]]; then
            download "$url" "$work/upstream.rpm"
            require_hash "$work/upstream.rpm" "$upstream_sha"
            rpm2archive -n - < "$work/upstream.rpm" | tar -xOf - "$member" > "$work/sample"
            rm -- "$work/upstream.rpm"
        else
            download "$url" "$work/sample"
        fi
        require_hash "$work/sample" "$sha"
        mkdir -p -- "$(dirname -- "$target/$file")"
        mv -- "$work/sample" "$target/$file"
    fi
}

# Read identity from package metadata, never guess it from a package filename.
# Package tools use different descriptions of an absent epoch/release/source.
identity() {
    local file=$1 format=$2 url=$3 metadata name epoch=0 version release='' arch source payload evr
    case "$format" in
        rpm)
            metadata=$(rpm -qp --nosignature --qf "%{NAME}${separator}%{EPOCHNUM}${separator}%{VERSION}${separator}%{RELEASE}${separator}%{ARCH}${separator}%{SOURCERPM}${separator}%{PAYLOADCOMPRESSOR}" "$file") || return
            IFS=$separator read -r name epoch version release arch source payload <<< "$metadata"
            if [[ $source == '(none)' ]]; then
                source=''
            else
                source=${source%.*.rpm}
                source=${source%-*-*}
            fi
            ;;
        deb)
            name=$(dpkg-deb -f "$file" Package) || return
            evr=$(dpkg-deb -f "$file" Version) || return
            arch=$(dpkg-deb -f "$file" Architecture) || return
            source=$(dpkg-deb -f "$file" Source) || return
            source=${source%% *}
            source=${source:-$name}
            payload=$(ar t "$file" | awk '/^data\.tar($|\.)/ { print }') || return
            payload=${payload#data.tar}
            payload=${payload#.}
            payload=${payload:-none}
            ;;
        arch|apk)
            if [[ $format == arch ]]; then
                metadata=$(tar --force-local -xOf "$file" .PKGINFO) || return
                payload=${file##*.}
            else
                # APK v2 has concatenated gzip streams and APK-specific PAX keys.
                metadata=$(tar --warning=no-unknown-keyword --ignore-zeros -xzOf "$file" .PKGINFO) || return
                payload=gz
            fi
            name=$(awk -F ' = ' '$1 == "pkgname" { print $2 }' <<< "$metadata")
            evr=$(awk -F ' = ' '$1 == "pkgver" { print $2 }' <<< "$metadata")
            arch=$(awk -F ' = ' '$1 == "arch" { print $2 }' <<< "$metadata")
            source=$(awk -F ' = ' '$1 == "pkgbase" || $1 == "origin" { print $2 }' <<< "$metadata")
            source=${source:-$name}
            ;;
        module)
            payload=${file##*.}
            case "$payload" in
                xz) xz -dc -- "$file" > "$work/member.ko" || return;;
                zst) zstd -dc -- "$file" > "$work/member.ko" || return;;
                *) die "unknown module compression: $file";;
            esac
            metadata=$(readelf -p .modinfo "$work/member.ko") || return
            name=$(awk -F 'name=' 'NF == 2 && $1 ~ /] +$/ { print $2 }' <<< "$metadata")
            evr=$(awk -F 'vermagic=' 'NF == 2 { split($2, fields, " "); print fields[1] }' <<< "$metadata")
            version=${evr%%-*}
            release=${evr#*-}
            arch=$(readelf -h "$work/member.ko" | awk -F ':[[:space:]]*' '$1 ~ /Machine/ { print $2 }') || return
            case "$arch" in
                'Advanced Micro Devices X86-64') arch=x86_64;;
                *) die "unknown module architecture in $file: $arch";;
            esac
            source=${url##*/}
            source=${source%.*.rpm}
            source=${source%-*-*}
            ;;
        *) die "unknown package format: $format";;
    esac
    if [[ $format == deb || $format == arch || $format == apk ]]; then
        if [[ $evr == *:* ]]; then
            epoch=${evr%%:*}
            evr=${evr#*:}
        fi
        version=${evr%-*}
        [[ $evr != *-* ]] || release=${evr##*-}
    fi
    [[ -n $name && $epoch =~ ^[0-9]+$ && -n $version && -n $arch && -n $payload ]] \
        || die "incomplete package metadata: $file"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s' "$name" "$epoch" "$version" "$release" "$arch" "$source" "$payload"
}

require_header() {
    local actual
    IFS= read -r actual < "$1"
    [[ $actual == "$2" ]] || die "unexpected header: $1"
}

declare -A urls=() upstream_shas=() members=() seen=()
add_path() {
    local file=$1
    [[ $file =~ ^[a-zA-Z0-9._+:/~-]+$ && $file != /* && /$file/ != */../* && /$file/ != */./* ]] \
        || die "invalid relative corpus path: $file"
    [[ -z ${seen[$file]+present} ]] || die "duplicate corpus path: $file"
    seen[$file]=1
}

require_header "$root/sources.tsv" "$sources_header"
while IFS=$separator read -ru 3 file url upstream_sha member; do
    add_path "$file"
    urls[$file]=$url
    upstream_shas[$file]=$upstream_sha
    members[$file]=$member
done 3< <(tail -n +2 "$root/sources.tsv" | tr '\t' "$separator")
seen=()

require_header "$root/manifest.tsv" "$manifest_header"
printf '%s\n' "$manifest_header" > "$work/manifest.tsv"
while IFS=$separator read -ru 3 file format distro license sha _ _ _ _ _ _ _ features; do
    add_path "$file"
    url=${urls[$file]:?No pinned source for $file}
    materialize "$file" "$sha" "$url" "${upstream_shas[$file]}" "${members[$file]}"
    fields=$(identity "$target/$file" "$format" "$url") || die "could not read package metadata: $file"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$file" "$format" "$distro" "$license" "$sha" "$fields" "$features" >> "$work/manifest.tsv"
done 3< <(tail -n +2 "$root/manifest.tsv" | tr '\t' "$separator")

for file in "${!urls[@]}"; do
    [[ -z ${seen[$file]+present} ]] || continue
    [[ $file == *.sig && ${seen[${file%.sig}]+present} ]] || die "source row missing from manifest: $file"
    add_path "$file"
    materialize "$file" "${upstream_shas[$file]}" "${urls[$file]}"
done

if [[ $mode == --check ]]; then
    diff -u "$root/manifest.tsv" "$work/manifest.tsv"
elif [[ $mode == --full ]]; then
    require_header "$root/full.lock" "$lock_header"
    while IFS=$'\t' read -ru 3 file format distro license sha url; do
        add_path "$file"
        case "$format" in rpm|deb|arch|apk) :;; *) die "invalid full.lock format: $format";; esac
        materialize "$file" "$sha" "$url" '' '' full
        fields=$(identity "$target/$file" "$format" "$url") || die "could not read package metadata: $file"
        printf '%s\t%s\t%s\t%s\t%s\t%s\t\n' "$file" "$format" "$distro" "$license" "$sha" "$fields" >> "$work/manifest.tsv"
    done 3< <(tail -n +2 "$root/full.lock")
    mv -- "$work/manifest.tsv" "$target/manifest.tsv"
else
    mv -- "$work/manifest.tsv" "$root/manifest.tsv"
fi
