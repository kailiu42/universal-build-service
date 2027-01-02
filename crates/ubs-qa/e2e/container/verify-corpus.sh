#!/bin/sh
set -eu
export LC_ALL=C

die() {
    printf 'Corpus client: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die 'usage: verify-corpus.sh {zypper|dnf|apt|pacman|apk}'
client=$1
case "$client" in zypper|dnf|apt|pacman|apk) ;; *) die "unknown client: $client" ;; esac

input=/input
packages=$input/packages.list
probes=$input/probes.tsv
for file in repository.url pubkey.asc ca.crt packages.list; do
    [ -s "$input/$file" ] || die "missing or empty input: $file"
done
[ -f "$probes" ] || die 'missing probes.tsv'
url=$(cat "$input/repository.url")
case "$url" in
    *[[:space:][:cntrl:]]*) die 'invalid whitespace or control character in repository URL' ;;
    https://?*) ;;
    *) die 'expected an HTTPS repository URL' ;;
esac
url=${url%/}

# Check the input before making any changes to the container.
awk -F '\t' '
    function invalid() {
        printf "Invalid corpus TSV: %s:%d\n", FILENAME, FNR > "/dev/stderr"
        exit 1
    }
    FILENAME == ARGV[1] {
        if (NF != 2 || $1 !~ /^[A-Za-z0-9][A-Za-z0-9._+~-]*$/ ||
            $2 !~ /^[A-Za-z0-9][A-Za-z0-9.+_:~^%-]*$/ || $1 in packages)
            invalid()
        packages[$1] = 1
        next
    }
    NF != 3 || !($1 in packages) || $2 !~ /[^[:space:]]/ || length($3) == 0 { invalid() }
' "$packages" "$probes" || die 'invalid install or probe manifest'

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' 0
tab=$(printf '\t')
repo=ubs-e2e

rpm_project_key() {
    # The full stock RPM database is needed for installed dependencies, but
    # distro keys must not authorize a package in the UBS-only transaction.
    rpm_keys=$(rpm -qa 'gpg-pubkey')
    while IFS= read -r rpm_key; do
        [ -n "$rpm_key" ] || continue
        rpm -e -- "$rpm_key"
    done <<EOF
$rpm_keys
EOF
    rpm --import "$input/pubkey.asc"
}

rpm_version() {
    version=$(rpm -q --qf '%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n' -- "$1") || return
    printf '%s\n' "${version#0:}"
}

zypp() {
    zypper --non-interactive --reposd-dir "$scratch/repos" \
        --servicesd-dir "$scratch/services" --cache-dir "$scratch/cache" "$@"
}

dnf_repo() {
    dnf -y --noplugins --setopt="reposdir=$scratch/repos" --setopt="cachedir=$scratch/cache" \
        --setopt=install_weak_deps=False --disablerepo='*' --enablerepo="$repo" "$@"
}

alpm() {
    pacman --config "$scratch/pacman.conf" --noconfirm "$@"
}

apk_repo() {
    apk --keys-dir "$scratch/apk-keys" --repositories-file "$scratch/apk-repositories" \
        --no-cache --no-progress --timeout 30 "$@"
}

apk_local() {
    apk --repositories-file /dev/null "$@"
}

apk_checked() {
    apk_log=$(apk_repo "$@" 2>&1) || die "apk $*: $apk_log"
    printf '%s\n' "$apk_log"
    # apk-tools can report a rejected index as a warning without failing.
    if printf '%s\n' "$apk_log" | grep -Eq '^(WARNING|ERROR):'; then
        die "apk $*: rejected repository or transaction"
    fi
}

case "$client" in
    zypper)
        mkdir "$scratch/repos" "$scratch/services"
        cp "$input/ca.crt" /etc/pki/trust/anchors/ubs-e2e.crt
        update-ca-certificates
        rpm_project_key
        zypp addrepo --check --gpgcheck-strict "$url" "$repo"
        zypp refresh "$repo"
        ;;
    dnf)
        mkdir "$scratch/repos"
        rpm_project_key
        cat > "$scratch/repos/$repo.repo" <<EOF
[$repo]
name=UBS corpus
baseurl=$url
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file://$input/pubkey.asc
skip_if_unavailable=0
sslverify=1
sslcacert=$input/ca.crt
EOF
        dnf_repo --refresh makecache
        ;;
    apt)
        # APT accepts an armored .asc in Signed-By; the stock image needs no
        # bootstrap from a separate repository. Allow _apt to read both inputs.
        chmod 755 "$scratch"
        install -m 644 "$input/pubkey.asc" "$scratch/project.asc"
        install -m 644 "$input/ca.crt" "$scratch/ca.crt"
        mkdir "$scratch/lists" "$scratch/archives"
        cat > "$scratch/ubs.sources" <<EOF
Types: deb
URIs: $url/
Suites: ./
Signed-By: $scratch/project.asc
EOF
        export APT_CONFIG="$scratch/apt.conf" DEBIAN_FRONTEND=noninteractive
        cat > "$APT_CONFIG" <<EOF
Dir::Etc::Main "/dev/null";
Dir::Etc::Parts "/dev/null";
Dir::Etc::SourceList "$scratch/ubs.sources";
Dir::Etc::SourceParts "/dev/null";
Dir::State::Lists "$scratch/lists";
Dir::Cache::Archives "$scratch/archives";
Dir::Cache::PkgCache "";
Dir::Cache::SrcPkgCache "";
Acquire::Languages "none";
Acquire::https::CAInfo "$scratch/ca.crt";
Acquire::https::AllowRedirect "false";
APT::Update::Error-Mode "any";
EOF
        apt-get update
        ;;
    pacman)
        repo=ubs-e2e_corpus
        install -m 644 "$input/ca.crt" /etc/ca-certificates/trust-source/anchors/ubs-e2e.pem
        update-ca-trust extract
        mkdir -m 700 "$scratch/keyring"
        keys=$(gpg --batch --no-options --homedir "$scratch/keyring" \
            --with-colons --show-keys "$input/pubkey.asc") || die 'could not read the Arch project key'
        fingerprint=$(printf '%s\n' "$keys" | awk -F: '
            $1 == "pub" { primary++; want_fingerprint = 1 }
            $1 == "fpr" && want_fingerprint { fingerprint = $10; want_fingerprint = 0 }
            END {
                if (primary != 1 || fingerprint == "") exit 1
                print fingerprint
            }
        ') || die 'expected one Arch project key'
        pacman-key --gpgdir "$scratch/keyring" --init
        pacman-key --gpgdir "$scratch/keyring" --add "$input/pubkey.asc"
        pacman-key --gpgdir "$scratch/keyring" --lsign-key "$fingerprint"
        mkdir -p "$scratch/db/sync" "$scratch/cache"
        cp -a /var/lib/pacman/local "$scratch/db/local"
        cat > "$scratch/pacman.conf" <<EOF
[options]
Architecture = auto
SigLevel = Required TrustedOnly
LocalFileSigLevel = Required TrustedOnly
DBPath = $scratch/db
CacheDir = $scratch/cache
GPGDir = $scratch/keyring
LogFile = $scratch/pacman.log

[$repo]
Server = $url
EOF
        alpm -Sy
        ;;
    apk)
        # The caller derives the SPKI and filename from the pinned project key.
        [ -s "$input/project-key.pem" ] && [ -s "$input/key-name" ] ||
            die 'missing the APK project SPKI or signature key filename'
        apk_key=$(cat "$input/key-name")
        case "$apk_key" in
            .*|*[!A-Za-z0-9_.@+:-]*) die "unsafe APK key filename: $apk_key" ;;
            ?*.rsa.pub) ;;
            *) die "unexpected APK key filename: $apk_key" ;;
        esac
        mkdir "$scratch/apk-keys"
        cp "$input/project-key.pem" "$scratch/apk-keys/$apk_key"
        # apk-tools 2.x prefers this CA file over the system trust store.
        cp "$input/ca.crt" /etc/apk/ca.pem
        export SSL_CERT_FILE=/etc/apk/ca.pem SSL_CERT_DIR="$scratch/no-other-ca"
        printf '%s\n' "$url" > "$scratch/apk-repositories"
        apk_checked update
        printf '%s\n' "$apk_log" | grep -Eq '^OK: [1-9][0-9]* distinct packages available$' ||
            die 'APK did not load a nonempty authenticated index'
        ;;
esac

# Give the solver all targets together. An image's existing copy of the exact
# version must still be reinstalled from UBS, not accepted as an install.
set --
while IFS="$tab" read -r package expected || [ -n "$package" ]; do
    case "$client" in
        zypper) set -- "$@" "$package=$expected" ;;
        apt)
            # --reinstall alone can succeed even when the installed version is
            # not downloadable. madison only lists versions from the source.
            available=$(apt-cache madison "$package")
            printf '%s\n' "$available" | awk -F ' *[|] *' -v version="$expected" \
                '$2 == version { found = 1 } END { exit !found }' ||
                die "not available from UBS: $package=$expected"
            set -- "$@" "$package=$expected"
            ;;
        dnf)
            target=$package-${expected#0:}
            set -- "$@" "$target"
            if installed=$(rpm_version "$package" 2>/dev/null) && [ "$installed" = "${expected#0:}" ]; then
                printf '%s\n' "$target" >> "$scratch/reinstall"
            fi
            ;;
        pacman) set -- "$@" "$repo/$package" ;;
        apk)
            set -- "$@" "$package=$expected"
            if apk_local info -e "$package=$expected" >/dev/null; then
                printf '%s\n' "$package" >> "$scratch/reinstall"
            fi
            ;;
    esac
done < "$packages"

case "$client" in
    zypper) zypp --no-refresh install --from "$repo" --force --no-recommends "$@" ;;
    dnf) dnf_repo install "$@" ;;
    apt) apt-get -y --no-install-recommends --allow-downgrades --reinstall install "$@" ;;
    pacman) alpm -S "$@" ;;
    apk) apk_checked add "$@" ;;
esac

if [ -s "$scratch/reinstall" ]; then
    set --
    while IFS= read -r target; do
        set -- "$@" "$target"
    done < "$scratch/reinstall"
    case "$client" in
        dnf) dnf_repo reinstall "$@" ;;
        apk) apk_checked fix --reinstall "$@" ;;
    esac
fi

while IFS="$tab" read -r package expected || [ -n "$package" ]; do
    case "$client" in
        zypper|dnf)
            actual=$(rpm_version "$package") || die "not installed: $package"
            expected=${expected#0:}
            ;;
        apt)
            status=$(dpkg-query -W -f='${db:Status-Status}\t${Version}' -- "$package") ||
                die "not installed: $package"
            [ "${status%%"$tab"*}" = installed ] || die "not installed: $package"
            actual=${status#*"$tab"}
            ;;
        pacman)
            status=$(alpm -Q "$package") || die "not installed: $package"
            actual=${status#"$package "}
            ;;
        apk)
            status=$(apk_local list --installed "$package") || die "not installed: $package"
            [ -n "$status" ] || die "not installed: $package"
            actual=${status%% *}
            actual=${actual#"$package-"}
            ;;
    esac
    [ "$actual" = "$expected" ] || die "$package: expected $expected, got $actual"
    printf 'Installed %s %s\n' "$package" "$actual"
done < "$packages"

while IFS="$tab" read -r package command expected || [ -n "$package" ]; do
    output=$(/bin/sh -eu -c "$command" </dev/null 2>&1) || die "$package: probe failed: $command: $output"
    case "$output" in
        *"$expected"*) printf 'Probe %s: %s\n' "$package" "$output" ;;
        *) die "$package: probe did not contain '$expected': $output" ;;
    esac
done < "$probes"
