#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../../.." && pwd)
state=$repo/deploy/kind/.state
work=${UBS_E2E_WORK:-$repo/target/compat/e2e}
account=ubs-qa-podman
stem=ubs-worker-podman-$account
unit=ubs-worker-podman@$account.service
loader=$stem-image
template=/etc/systemd/system/ubs-worker-podman@.service
binary=/usr/bin/ubs-worker
config=/etc/ubs/worker-$account.yaml
private=/etc/ubs/$account
home=/var/lib/$stem
cache=/var/cache/$stem
runtime=/run/$stem
owner=$work/private/podman-owner
image=localhost/ubs-pod-worker:smoke
ready=http://127.0.0.1:9466/readyz
subids=65536

die() { printf 'QA Podman worker: %s\n' "$*" >&2; exit 1; }
root() { sudo -n "$@"; }
redact() { bash "$here/env.sh" redact; }

local_docker() {
    [[ ${KIND_EXPERIMENTAL_PROVIDER:-docker} == docker ]] ||
        die 'use Docker for kind; only the external worker uses Podman'
    local endpoint=${DOCKER_HOST:-}
    if [[ -n ${DOCKER_CONTEXT:-} || -z $endpoint ]]; then
        endpoint=$(docker context inspect --format '{{.Endpoints.docker.Host}}') ||
            die 'cannot find the Docker endpoint'
    fi
    [[ $endpoint == unix:///* ]] || die 'Docker must use a local Unix socket'
}

host_check() {
    local tool options version controller
    [[ $EUID != 0 && $(uname -sm) == 'Linux x86_64' ]] ||
        die 'run as an unprivileged user on a disposable x86_64 Linux host'
    for tool in curl docker getent openssl ss sudo systemctl systemd-run crun; do
        command -v "$tool" >/dev/null || die "missing host tool: $tool"
    done
    root true || die 'passwordless sudo is required to install the unchanged systemd service'
    local_docker
    [[ -x /usr/bin/podman && -u /usr/bin/newuidmap && -u /usr/bin/newgidmap ]] ||
        die 'install host Podman and the setuid uidmap package'
    options=$(/usr/bin/podman create --help)
    [[ $options == *--no-hostname* && $options == *--unsetenv-all* ]] ||
        die 'Podman is missing worker-required create flags; use Ubuntu 26.04 Podman 5.7 or a compatible release'
    version=$(systemctl --version | awk 'NR == 1 { print $2 }')
    if [[ ! $version =~ ^[0-9]+$ ]] || (( version < 254 )); then
        die 'systemd >= 254 is required for DelegateSubgroup='
    fi
    [[ -d /run/systemd/system && $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]] ||
        die 'systemd and a unified cgroup v2 hierarchy are required'
    for controller in cpu memory pids; do
        grep -qw "$controller" /sys/fs/cgroup/cgroup.controllers ||
            die "cgroup v2 is missing $controller"
    done
    case $(stat -fc %T /var/lib) in
        ext2/ext3|xfs|btrfs) ;;
        *) die '/var/lib must use a local ext4, XFS, or btrfs filesystem' ;;
    esac
    [[ -f /etc/subuid && -f /etc/subgid ]] || die 'configure local subordinate UID/GID allocation'
}

build_image() {
    local_docker
    local revision
    revision=$(git -C "$repo" rev-parse --short=12 HEAD)
    docker build --platform linux/amd64 --build-arg "UBS_GIT_COMMIT=$revision" \
        --target pod-worker -f "$repo/deploy/container/Containerfile" -t "$image" "$repo"
}

owns_worker() {
    [[ -s $owner ]] && root cmp -s -- "$private/owner" - <"$owner"
}

check_cluster() {
    local node host
    [[ -s $work/private/cluster-owner && -s $state/domain &&
        -s $state/kubeconfig && -s $state/ca.crt && -s $state/credentials.env ]] ||
        die 'run env.sh up and deploy first'
    node=$(docker inspect --format '{{.Id}}' ubs-dev-control-plane)
    [[ $node == "$(<"$work/private/cluster-owner")" ]] || die 'not an e2e-owned kind cluster'
    read -r domain <"$state/domain"
    [[ $domain == ubs.localhost || $domain =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.test$ ]] ||
        die 'invalid kind domain'
    for host in "id.$domain" "storage.$domain" "worker.$domain"; do
        getent ahostsv4 "$host" |
            awk '$1 != "127.0.0.1" { bad = 1 } END { exit (NR == 0 || bad) }' ||
            die "$host must resolve to IPv4 loopback (add a 127.0.0.1 /etc/hosts entry)"
    done
    curl --fail --silent --show-error --noproxy '*' --connect-timeout 2 --max-time 8 \
        --cacert "$state/ca.crt" "https://id.$domain:8443/realms/ubs/.well-known/openid-configuration" >/dev/null
}

install_binary() (
    local container tmp
    tmp=$(mktemp -d "$work/private/podman-bin.XXXXXXXX")
    container=''
    trap 'if [[ -n $container ]]; then docker rm "$container" >/dev/null; fi; rm -rf -- "$tmp"' EXIT
    # Only copy the daemon binary out. Never start the Docker container.
    container=$(docker create --platform linux/amd64 "$image")
    docker cp "$container:/usr/local/bin/ubs-worker" "$tmp/ubs-worker"
    root install -o root -g root -m 0755 "$tmp/ubs-worker" "$binary"
)

load_image() {
    # Podman persists the runroot path in its storage database. Reuse the
    # worker's HOME and runtime path, but let systemd clean the importer
    # cgroup and RuntimeDirectory before starting the worker.
    docker save "$image" | root systemd-run --quiet --pipe --wait --collect --unit "$loader" \
        --property="User=$account" --property="Group=$account" --property=Delegate=yes \
        --property=DelegateSubgroup=supervisor --property=RuntimeMaxSec=5min \
        --property="RuntimeDirectory=$stem" --property=RuntimeDirectoryMode=0700 \
        --setenv="HOME=$home" --setenv="XDG_RUNTIME_DIR=$runtime" \
        /usr/bin/sh -ec '
            /usr/bin/podman --remote=false --cgroup-manager=cgroupfs load
            /usr/bin/podman --remote=false --cgroup-manager=cgroupfs image exists -- "$1"
        ' sh "$image"
}

check_subids() {
    # useradd allocates free ranges. Also reject missing or overlapping
    # ranges, including entries keyed by the numeric owner ID.
    local table
    for table in /etc/subuid /etc/subgid; do
        awk -F: -v name="$account" -v uid="$(id -u "$account")" -v count="$subids" '
            { begin[NR] = $2; end[NR] = $2 + $3 }
            ($1 == name || $1 == uid) && $3 >= count { selected = NR }
            END {
                if (!selected) exit 1
                for (i = 1; i <= NR; ++i)
                    if (i != selected && begin[i] < end[selected] && begin[selected] < end[i]) exit 1
            }
        ' "$table" || die "missing or overlapping subordinate ID range in $table"
    done
}

worker_journal() {
    local since
    since=$(stat -c %Y "$owner")
    { root journalctl -b --since="@$since" --unit="$unit" --unit="$loader.service" \
        --no-pager --output=short-precise --lines=2000 2>&1 || true; } | redact
}

up() {
    local format=$1 path secret_start main_pid uid
    case $format in rpm|deb|arch|apk) ;; *) die 'format must be rpm, deb, arch, or apk' ;; esac
    host_check
    check_cluster
    docker image inspect "$image" >/dev/null || die 'run env.sh images first'
    [[ ! -e $owner ]] || die 'remove the previous fixture with down first'
    if getent passwd "$account" >/dev/null || getent group "$account" >/dev/null; then
        die "refusing to reuse account or group $account"
    fi
    for path in "$config" "$template" "$binary" "$private" "$home" "$cache" "$runtime"; do
        if root test -e "$path" || root test -L "$path"; then
            die "refusing to overwrite $path"
        fi
    done
    [[ -z $(systemctl show --property=FragmentPath --value "$unit") &&
        -z $(systemctl show --property=DropInPaths --value "$unit") ]] ||
        die "a systemd definition for $unit already exists"
    [[ -z $(ss -H -ltn 'sport = :9466') ]] || die 'worker telemetry port 9466 is in use'

    if ! root test -d /etc/ubs; then
        # sudo inherits the fixture's private umask. The service account must
        # be able to traverse this directory, not read the secrets within it.
        root install -d -m 0755 /etc/ubs
    fi
    root mkdir -m 0700 "$private"
    openssl rand -hex 32 >"$owner"
    root install -m 0600 "$owner" "$private/owner"
    # A locked, non-system login account gets its own subordinate ranges
    # from shadow's free range allocator; no fixed IDs or shared mappings.
    root useradd --user-group --no-create-home --no-log-init --home-dir "$home" \
        --shell /usr/sbin/nologin -K "SUB_UID_COUNT=$subids" -K "SUB_GID_COUNT=$subids" "$account"
    uid=$(id -u "$account")
    [[ $uid != 0 && $(id -G "$account") == "$(id -g "$account")" ]] ||
        die 'fixture account must be nonroot and have no supplementary groups'
    check_subids
    root install -d -m 0710 -o root -g "$account" "$private"
    root install -d -m 0700 -o "$account" -g "$account" "$home" "$cache"
    root install -m 0640 -o root -g "$account" "$state/ca.crt" "$private/ca.crt"
    secret_start='^UBS_WORKER_SECRET=\([[:xdigit:]]\{64\}\)$'
    sed -n "s/$secret_start/\1/p" "$state/credentials.env" |
        root install -m 0400 -o "$account" -g "$account" /dev/stdin "$private/client-secret"
    root test -s "$private/client-secret" || die 'missing kind OIDC worker credential'

    root install -m 0640 -o root -g "$account" /dev/stdin "$config" <<YAML
worker:
  id: $account
  pool: qa-podman
  hostarch: x86_64
  slots: 1
  jobs: 2
gateway:
  url: https://worker.$domain:9443
  ca_file: $private/ca.crt
oidc:
  issuer: https://id.$domain:8443/realms/ubs
  client_id: ubs-worker-default
  client_secret_file: $private/client-secret
  ca_file: $private/ca.crt
storage:
  trusted_origins: [https://storage.$domain:8443]
  ca_file: $private/ca.crt
provider:
  kind: podman
  podman:
    userns_size: $subids
workloads:
  package:
    formats: [$format]
    images:
      $format: $image
build:
  root_dir: $home/roots
capacity:
  cpu_millis: 2000
  memory: 2GiB
  disk: 16GiB
cache:
  dir: $cache
  size: 4GiB
telemetry:
  listen: 127.0.0.1:9466
YAML
    sudo -n -u "$account" test -r "$config" ||
        die "service account cannot read $config (check /etc/ubs traversal)"
    sudo -n -u "$account" test -r "$private/client-secret" ||
        die 'service account cannot read its credential'
    install_binary
    load_image
    root install -o root -g root -m 0644 "$repo/deploy/worker/ubs-worker-podman@.service" "$template"
    root systemctl daemon-reload
    [[ $(systemctl show --property=FragmentPath --value "$unit") == "$template" &&
        -z $(systemctl show --property=DropInPaths --value "$unit") ]] ||
        die 'expected the unchanged repository unit without systemd drop-ins'
    if ! root systemctl start "$unit" ||
        ! curl --fail --silent --show-error --noproxy '*' --retry 30 --retry-delay 2 \
            --retry-all-errors --retry-max-time 60 --connect-timeout 1 --max-time 2 "$ready" >/dev/null; then
        worker_journal >&2
        die "$unit did not report an active gateway session at /readyz"
    fi
    main_pid=$(systemctl show --property=MainPID --value "$unit")
    [[ $main_pid =~ ^[1-9][0-9]*$ && $(stat -c %u "/proc/$main_pid") == "$uid" ]] ||
        die "$unit must run as the dedicated account"
    printf 'Ready: %s (qa-podman, %s)\n' "$unit" "$format"
}

collect() {
    local out=$1
    owns_worker || return 0
    mkdir -p "$out"
    worker_journal >"$out/podman-worker.log"
    { systemctl show "$unit" \
        --property=ActiveState,SubState,Result,ExecMainStatus,User,Group,Delegate,ControlGroup,FragmentPath,DropInPaths \
        2>&1 || true; } | redact >"$out/podman-worker-unit.txt"
    { curl --silent --show-error --noproxy '*' --include --max-time 2 "$ready" 2>&1 || true; } |
        redact >"$out/podman-worker-readyz.txt"
}

down() {
    [[ -e $owner ]] || return 0
    owns_worker || die 'refusing to remove a worker owned by another fixture'
    if [[ -f $template ]]; then
        root systemctl stop "$unit"
    fi
    if [[ $(systemctl show --property=LoadState --value "$loader.service") == loaded ]]; then
        root systemctl stop "$loader.service"
    fi
    root rm -f -- "$template" "$config" "$binary"
    root systemctl daemon-reload
    # These directories and the account were required to be absent before
    # installation. userdel removes the automatically allocated subids.
    root rm -rf --one-file-system -- "$home" "$cache" "$runtime"
    if getent passwd "$account" >/dev/null; then
        root userdel "$account"
    fi
    if getent group "$account" >/dev/null; then
        root groupdel "$account"
    fi
    root rm -f -- "$private/ca.crt" "$private/client-secret" "$private/owner"
    root rmdir -- "$private"
    rm -- "$owner"
}

case ${1:-}:$# in
    host-check:1) host_check ;;
    image:1) build_image ;;
    up:2) up "$2" ;;
    collect:2) collect "$2" ;;
    down:1) down ;;
    *) printf 'Usage: %s {up rpm|deb|arch|apk|collect REPORT-DIR|down}\n' "$0" >&2; exit 2 ;;
esac
