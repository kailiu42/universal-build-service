#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s [--dry-run] <40-character commit SHA or tagged/digest image ref>\n' "${0##*/}"
}

fail() {
    printf 'upgrade-worker: %s\n' "$*" >&2
    exit 1
}

image=
dry_run=false
while (( $# )); do
    case $1 in
        --dry-run) dry_run=true ;;
        -h|--help) usage; exit 0 ;;
        -*) fail "unknown option: $1" ;;
        *)
            [[ -z $image ]] || fail "specify exactly one target image or commit"
            image=$1
            ;;
    esac
    shift
done
if [[ -z $image ]]; then
    usage >&2
    exit 2
fi

repository=ghcr.io/kailiu42/ubs-worker
name='([a-z0-9][a-z0-9._:-]*/)*[a-z0-9][a-z0-9._-]*'
tag='[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}'
if [[ $image =~ ^[[:xdigit:]]{40}$ ]]; then
    image="$repository:sha-${image,,}"
elif ! [[ $image =~ ^$name:$tag$ || $image =~ ^$name(:$tag)?@sha256:[a-f0-9]{64}$ ]]; then
    fail "expected a 40-character commit SHA or a tagged/digest image ref"
elif [[ $image == *:latest ]]; then
    fail "use a release tag or digest, not latest"
fi

worker=/usr/bin/ubs-worker
kvm_config=/etc/ubs/worker-staging-kvm.yaml
podman_config=/etc/ubs/worker-staging-podman.yaml
units=(ubs-worker-kvm@staging-kvm.service ubs-worker-podman@staging-podman.service)
kvm_ready=http://127.0.0.1:9464/readyz
podman_ready=http://127.0.0.1:9466/readyz

if "$dry_run"; then
    printf '%s\n' \
        "Would pull $image (up to 5 attempts) and extract $worker." \
        "Would stop ${units[*]} and wait for drain." \
        "Would install $worker (0755) and restore its SELinux context if available." \
        "Would update the pinned executor image in $podman_config." \
        "Would validate $kvm_config as root and $podman_config as staging-podman." \
        "Would start both units and require HTTP 200 from $kvm_ready and $podman_ready."
    exit 0
fi

(( EUID == 0 )) || fail "run as root (or use --dry-run)"
if ! command -v restorecon >/dev/null && [[ -r /sys/fs/selinux/enforce ]] &&
    [[ $(< /sys/fs/selinux/enforce) == 1 ]]; then
    fail "restorecon is required on an SELinux Enforcing host"
fi
[[ -f $podman_config && ! -L $podman_config ]] ||
    fail "expected a regular, non-symlink config at $podman_config"
[[ -r $kvm_config ]] || fail "cannot read $kvm_config"

container=
work=
staged_config=
cleanup() {
    if [[ -n $container ]]; then
        podman rm -- "$container" >/dev/null ||
            printf 'upgrade-worker: could not remove container %s\n' "$container" >&2
    fi
    if [[ -n $work ]]; then
        rm -rf -- "$work"
    fi
    if [[ -n $staged_config ]]; then
        rm -f -- "$staged_config"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Prepare the new YAML before taking either worker offline. Edit only
# matching scalar values under the block-style package images map.
staged_config=$(mktemp -- "${podman_config}.XXXXXX")
cp -a -- "$podman_config" "$staged_config"
if ! awk -v image="$image" -v quote="'" '
    /^[[:blank:]]*(#|$)/ { print; next }
    {
        indent = match($0, /[^ ]/) - 1
        if (images && indent <= images) images = 0
        if (package && indent <= package) package = 0
        if (indent == 0) {
            workloads = ($0 ~ /^workloads:[[:blank:]]*(#.*)?$/)
            workload_child = 0
        }
        if (workloads && indent > 0) {
            if (!workload_child) workload_child = indent
            if (indent == workload_child && $0 ~ /^ +package:[[:blank:]]*(#.*)?$/) {
                package = indent
                package_child = 0
            }
        }
        if (package && indent > package && !package_child) package_child = indent
        if (package && indent == package_child &&
            $0 ~ /^ +images:[[:blank:]]*(#.*)?$/) {
            images = indent
            entry = 0
        } else if (images && indent > images) {
            if (!entry) entry = indent
            if (indent == entry &&
                match($0, /^ +[[:alnum:]_-]+:[[:blank:]]+/)) {
                value = substr($0, RLENGTH + 1)
                sub(/[[:blank:]]+#.*$/, "", value)
                sub(/[[:blank:]]+$/, "", value)
                first = substr(value, 1, 1)
                if ((first == "\"" || first == quote) &&
                    substr(value, length(value), 1) == first)
                    value = substr(value, 2, length(value) - 2)
                if (value ~ /^ghcr[.]io\/kailiu42\/ubs-worker:sha-[[:xdigit:]]+$/) {
                    sub(/ghcr[.]io\/kailiu42\/ubs-worker:sha-[[:xdigit:]]+/, image)
                    updated++
                } else if (value == image) {
                    updated++
                }
            }
        }
        print
    }
    END { if (!updated) exit 1 }
' "$podman_config" > "$staged_config"; then
    fail "no pinned $repository:sha-... executor found in $podman_config"
fi

for (( attempt = 1; attempt <= 5; attempt++ )); do
    if podman pull -- "$image"; then
        break
    fi
    (( attempt < 5 )) || fail "could not pull $image after $attempt attempts"
    printf 'upgrade-worker: pull attempt %s failed; retrying in 5s\n' "$attempt" >&2
    sleep 5
done

work=$(mktemp -d)
container=$(podman create --pull=never -- "$image")
podman cp "$container:$worker" "$work/ubs-worker"
[[ -f $work/ubs-worker && ! -L $work/ubs-worker && -s $work/ubs-worker ]] ||
    fail "image did not yield a regular, nonempty $worker"
podman rm -- "$container" >/dev/null
container=

printf 'Stopping both Staging worker units to drain jobs.\n'
systemctl stop "${units[@]}"
install -o root -g root -m 0755 -- "$work/ubs-worker" "$worker"
if command -v restorecon >/dev/null; then
    restorecon -v "$worker"
fi
mv -fT -- "$staged_config" "$podman_config"
staged_config=

"$worker" config validate --config "$kvm_config"
sudo -u staging-podman -- "$worker" config validate --config "$podman_config"
systemctl start "${units[@]}"

ready_status() {
    curl --disable --noproxy '*' --silent --output /dev/null \
        --max-time 2 --write-out '%{http_code}' "$1"
}

deadline=$(( SECONDS + 60 ))
while :; do
    kvm_status=$(ready_status "$kvm_ready") || kvm_status=unreachable
    podman_status=$(ready_status "$podman_ready") || podman_status=unreachable
    if [[ $kvm_status == 200 && $podman_status == 200 ]]; then
        printf 'Both Staging worker readiness endpoints returned HTTP 200.\n'
        exit 0
    fi
    (( SECONDS < deadline )) ||
        fail "readiness timed out (KVM: $kvm_status, Podman: $podman_status); inspect both units before proceeding"
    sleep 2
done
