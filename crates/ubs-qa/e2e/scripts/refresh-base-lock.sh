#!/usr/bin/env bash
set -euo pipefail

base=$(cd "$(dirname "$0")/../fixtures/base" && pwd)
seed="$base/rpms.lock"
output=$seed
overlay=0
if (( $# )); then
    if [[ $1 != --output || $# -lt 3 || -z $2 ]]; then
        printf 'Usage: %s [--output FILE PACKAGE...]\n' "$0" >&2
        exit 2
    fi
    output=$2
    if [[ $output -ef $seed ]]; then
        printf 'Overlay output must not be the base lock: %s\n' "$output" >&2
        exit 2
    fi
    overlay=1
    shift 2
    for package; do
        if [[ ! $package =~ ^[a-zA-Z0-9][a-zA-Z0-9._+-]*$ || $package == kernel-obs-build || $package == kernel-ubs ]]; then
            printf 'Invalid overlay package root: %s\n' "$package" >&2
            exit 2
        fi
    done
else
    set -- rpm-build bash coreutils gzip make sed grep gawk tar xz diffutils findutils patch which perl-base hostname \
        e2fsprogs libext2fs2 libcom_err2 libz1
fi

engine=${CONTAINER_ENGINE:-docker}
image=registry.opensuse.org/opensuse/leap@sha256:613e8f412410c9e4ea2b11da08ecb27d8e87a05d7fb5d3805ba1366a469075f3
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
chmod 777 "$tmp"

"$engine" run --rm -v "$tmp:/out" -v "$base/keys:/keys:ro" "$image" sh -ec '
  export LC_ALL=C
  mkdir -p /target /trusted
  rpm --root /target --initdb
  rpm --root /trusted --initdb
  for key in /keys/*.asc; do
    rpm --root /target --import "$key"
    rpm --root /trusted --import "$key"
  done
  zypper --root /target -n ar -f https://download.opensuse.org/distribution/leap/16.0/repo/oss/ oss
  zypper --root /target -n --gpg-auto-import-keys refresh
  zypper --root /target -n install --download-only --no-recommends "$@"
  {
    printf "# NEVRA\trepository path\tsha256\n"
    for file in /target/var/cache/zypp/packages/oss/*/*.rpm; do
      header=$(rpm -qp --qf "%{NAME} %{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}" "$file")
      case ${header%% *} in kernel-obs-build|kernel-ubs) continue ;; esac
      # Check against the committed release keys, not keys added by zypper.
      signature=$(rpmkeys --root /trusted --checksig "$file")
      printf "%s\n" "$signature" >&2
      case ${signature#*:} in
        *signature*) ;;
        *) printf "RPM is not signed: %s\n" "$file" >&2; exit 1 ;;
      esac
      nevra=${header#* }
      arch=${nevra##*.}
      sum=$(sha256sum "$file")
      printf "%s\t%s/%s.rpm\t%s\n" "$nevra" "$arch" "$nevra" "${sum%% *}"
    done
  } > /tmp/rpms.unsorted
  sort /tmp/rpms.unsorted > /out/rpms.lock
' sh "$@"

if (( overlay )); then
    # The consumer merges the locks and permits only one version per package.
    awk -F '\t' '
        function name(nevra) {
            sub(/-[^-]+-[^-]+\.[^.]+$/, "", nevra)
            return nevra
        }
        FILENAME == ARGV[1] {
            if (NF && !/^#/) pinned[name($1)] = $0
            next
        }
        !NF || /^#/ { print; next }
        !(name($1) in pinned) { print; next }
        $0 != pinned[name($1)] {
            print "Repository package differs from the base lock: " $1 > "/dev/stderr"
            exit 1
        }
    ' "$seed" "$tmp/rpms.lock" > "$tmp/overlay.lock"
    cp -- "$tmp/overlay.lock" "$output"
else
    cp -- "$tmp/rpms.lock" "$output"
fi
