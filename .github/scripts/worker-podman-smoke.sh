#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

die() {
    printf 'worker Podman smoke: %s\n' "$*" >&2
    exit 1
}

[[ $# == 1 && -n $1 ]] || die "usage: bash $0 <docker-image>"
[[ $(uname -m) == x86_64 && $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]] ||
    die 'requires an x86_64 host with unified cgroup v2'
uid=$(id -u)
[[ $uid != 0 ]] || die 'run this as a nonroot account, not under sudo'
account=$(id -un)
group=$(id -gn)
[[ -x /usr/bin/podman ]] || die 'install /usr/bin/podman'
for helper in newuidmap newgidmap; do
    command -v "$helper" >/dev/null || die "install $helper"
done

# The test needs 65536 subordinate IDs for one build slot. If the account
# lacks them, allocate above all existing ranges, separately for UIDs and GIDs.
missing_subids() {
    awk -F: -v account="$account" -v uid="$uid" '
        BEGIN { next_id = 100000 }
        $1 == account || $1 == uid { available += $3 }
        $2 + $3 > next_id { next_id = $2 + $3 }
        END {
            if (available >= 65536) exit
            last = next_id + 65535
            if (last > 4294967294) exit 1
            printf "%.0f-%.0f\n", next_id, last
        }
    ' "$1"
}

subuids=$(missing_subids /etc/subuid) || die 'cannot find room for a subordinate UID range'
subgids=$(missing_subids /etc/subgid) || die 'cannot find room for a subordinate GID range'
apparmor_key=kernel.apparmor_restrict_unprivileged_userns
apparmor_previous=
# shellcheck source=/dev/null
if [[ -e /proc/sys/kernel/apparmor_restrict_unprivileged_userns ]] &&
    (. /etc/os-release; [[ $ID == ubuntu ]]); then
    apparmor_previous=$(sysctl -n "$apparmor_key")
fi

user_unit=0
run_unit=(sudo systemd-run)
control_unit=(sudo systemctl)
identity=(--uid="$account" --gid="$group")
if [[ ${GITHUB_ACTIONS:-} != true && -z $subuids && -z $subgids &&
      ${apparmor_previous:-0} == 0 ]] &&
    version=$(systemctl --user show --property=Version --value 2>/dev/null); then
    user_unit=1
    run_unit=(systemd-run --user)
    control_unit=(systemctl --user)
    identity=()
else
    version=$(systemctl show --property=Version --value)
fi
if ! [[ $version =~ ^([0-9]+) ]] || (( BASH_REMATCH[1] < 254 )); then
    die "requires systemd 254 or newer for DelegateSubgroup (found $version)"
fi

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
temp_root=${RUNNER_TEMP:-${TMPDIR:-/tmp}}
leap_fixture=${UBS_LEAP_PATCH_FIXTURE:-$temp_root/ubs-leap-patch-fixture}
euler_fixture=${UBS_OPENEULER_ZLIB_FIXTURE:-$temp_root/ubs-openeuler-zlib-fixture}
smoke_image=${UBS_PODMAN_SMOKE_IMAGE:-localhost/ubs-worker:smoke}
temp_root=$(realpath -- "$temp_root")
work=$(mktemp -d -- "$temp_root/ubs-worker-podman-smoke.XXXXXXXX")
name=${work##*/}
unit=$name.service
run_log=$work/smoke.log
unit_started=0
apparmor_changed=0
added_subuids=
added_subgids=

cleanup() {
    local status=$? failed=0 retain_work=0 listed
    trap '' INT TERM
    set +e
    if (( status != 0 )) && [[ -n ${GITHUB_STEP_SUMMARY:-} && -s $run_log ]]; then
        {
            printf '### Rootless Podman RPM smoke failed\n\n```text\n'
            tail -n 160 -- "$run_log" | tail -c 65536
            printf '\n```\n'
        } >> "$GITHUB_STEP_SUMMARY"
        cp -- "$run_log" "$temp_root/ubs-worker-podman-smoke.log" || failed=1
    fi
    if (( unit_started )); then
        # --collect may already have unloaded the service.
        if ! "${control_unit[@]}" stop "$unit" 2>/dev/null &&
            { ! listed=$("${control_unit[@]}" list-units --all --no-legend --plain "$unit") ||
                [[ -n $listed ]]; }; then
            printf 'Could not stop %s; retaining its state at %s\n' \
                "$unit" "${local_home:-/var/lib/$name}" >&2
            failed=1
            retain_work=1
        elif (( ! user_unit )); then
            sudo rm -rf --one-file-system -- "/var/lib/$name" || failed=1
        fi
    fi
    if (( apparmor_changed )); then
        sudo sysctl -w "$apparmor_key=$apparmor_previous" || failed=1
    fi
    if [[ -n $added_subuids ]]; then
        sudo usermod --del-subuids "$added_subuids" "$account" || failed=1
    fi
    if [[ -n $added_subgids ]]; then
        sudo usermod --del-subgids "$added_subgids" "$account" || failed=1
    fi
    if (( ! retain_work )); then
        rm -rf --one-file-system -- "$work" || failed=1
    fi
    (( status != 0 )) || status=$failed
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

docker image save --output "$work/image.tar" -- "$1"
bash crates/ubs-builder/tests/fixtures/leap_patch/prepare.sh "$leap_fixture"
bash crates/ubs-builder/tests/fixtures/openeuler_zlib/prepare.sh "$euler_fixture"
leap_fixture=$(realpath -- "$leap_fixture")
euler_fixture=$(realpath -- "$euler_fixture")

if ! cargo test --locked -p ubs-worker --test rootless_podman --no-run \
    --message-format=json > "$work/cargo.json"; then
    jq -r 'select(.reason == "compiler-message") | .message.rendered // empty' \
        "$work/cargo.json" >&2
    die 'could not build the rootless Podman integration test'
fi
test_bin=$(jq -ers '
    [.[] | select(.reason == "compiler-artifact" and
        .target.name == "rootless_podman" and .profile.test and .executable != null) | .executable]
    | if length == 1 then .[0] else error("expected one rootless_podman test executable") end
' "$work/cargo.json")

local_home=
state=(-p StateDirectory="$name" -p StateDirectoryMode=0700)
if (( user_unit )); then
    local_home=$work/home
    mkdir -m 0700 -- "$local_home"
    state=()
fi
if [[ ${apparmor_previous:-0} != 0 ]]; then
    sudo sysctl -w "$apparmor_key=0"
    apparmor_changed=1
fi
if [[ -n $subuids ]]; then
    sudo usermod --add-subuids "$subuids" "$account"
    added_subuids=$subuids
fi
if [[ -n $subgids ]]; then
    sudo usermod --add-subgids "$subgids" "$account"
    added_subgids=$subgids
fi

unit_started=1
"${run_unit[@]}" --unit="$unit" "${identity[@]}" --wait --pipe --collect \
    --expand-environment=no -p Type=exec -p Delegate=yes -p DelegateSubgroup=supervisor \
    "${state[@]}" -p RuntimeDirectory="$name" -p RuntimeDirectoryMode=0700 -p LimitCORE=0 \
    -E UBS_PODMAN_SMOKE_IMAGE="$smoke_image" -E UBS_LEAP_PATCH_FIXTURE="$leap_fixture" \
    -E UBS_OPENEULER_ZLIB_FIXTURE="$euler_fixture" \
    /bin/bash -euc '
        IFS= read -r membership < /proc/self/cgroup
        if [[ $membership != 0::/*/supervisor ]]; then
            printf "systemd did not place the smoke process in a supervisor subgroup: %s\n" \
                "$membership" >&2
            exit 1
        fi
        parent=/sys/fs/cgroup${membership#0::}
        parent=${parent%/supervisor}
        controllers=$(<"$parent/cgroup.controllers")
        for controller in cpu memory pids; do
            if [[ " $controllers " != *" $controller "* ]]; then
                printf "Missing delegated %s controller in %s\n" "$controller" "$parent" >&2
                exit 1
            fi
        done
        if [[ ! -w $parent/cgroup.subtree_control ]] || IFS= read -r _ < "$parent/cgroup.procs"; then
            printf "Expected an empty writable delegated parent at %s\n" "$parent" >&2
            exit 1
        fi

        export HOME=${3:-${STATE_DIRECTORY:?}} XDG_RUNTIME_DIR=${RUNTIME_DIRECTORY:?}
        export TMPDIR=$HOME
        podman=(/usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin
            HOME="$HOME" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR"
            /usr/bin/podman --remote=false --cgroup-manager=cgroupfs)
        # Never load or reset the host store if site-wide configuration
        # overrides the private rootless defaults.
        store=$("${podman[@]}" info --format "{{.Store.GraphRoot}} {{.Store.RunRoot}} {{.Store.VolumePath}}")
        if [[ $store != "$HOME/.local/share/containers/storage $XDG_RUNTIME_DIR/containers $HOME/.local/share/containers/storage/volumes" ]]; then
            printf "Expected a private Podman store, found: %s\n" "$store" >&2
            exit 1
        fi
        if [[ -n $3 ]]; then
            # A system unit can have its store removed by root. Let Podman
            # unmount and remove the private rootless store for a user unit.
            remove_store() {
                status=$?
                "${podman[@]}" system reset --force ||
                    { (( status != 0 )) || status=1; }
                exit "$status"
            }
            trap remove_store EXIT
            trap '\''exit 130'\'' INT
            trap '\''exit 143'\'' TERM
        fi
        "${podman[@]}" load --input "$1"
        # Podman may load an OCI index as a single platform image whose ID
        # differs from the ID reported by Docker.
        image_id=$("${podman[@]}" images --no-trunc --quiet)
        if [[ ! $image_id =~ ^(sha256:)?[0-9a-f]{64}$ ]]; then
            printf "Expected one loaded Podman image ID, got: %s\n" "$image_id" >&2
            exit 1
        fi
        "${podman[@]}" tag -- "$image_id" "$UBS_PODMAN_SMOKE_IMAGE"
        status=0
        for test in \
            rootless_podman_rpm_smoke \
            rootless_podman_leap_patch_rpm_smoke \
            rootless_podman_openeuler_rpm_smoke; do
            "$2" --ignored --exact "$test" --nocapture || status=$?
        done
        exit "$status"
    ' worker-podman-smoke "$work/image.tar" "$test_bin" "$local_home" \
    </dev/null 2>&1 | tee "$run_log"
