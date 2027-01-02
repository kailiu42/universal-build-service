# SPDX-License-Identifier: Apache-2.0
# Shared helpers for the locked RPM fixtures.
# shellcheck shell=bash

fixture_init() {
    if ((BASH_VERSINFO[0] < 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] < 1))); then
        printf 'RPM fixture preparation requires Bash 5.1 or newer\n' >&2
        return 1
    fi

    fixture_jobs=${UBS_FIXTURE_JOBS:-12}
    if [[ ! $fixture_jobs =~ ^[1-9][0-9]{0,2}$ ]]; then
        printf 'UBS_FIXTURE_JOBS must be an integer from 1 to 999\n' >&2
        return 1
    fi

    declare -gA fixture_pending=()
    fixture_failures=()

    # Remove old in-cache staging files. New downloads stage beside the cache
    # so an interrupted preparation can be saved without archiving partial RPMs.
    rm -rf -- "$1"/.prepare.* "$1"/.rpm.*
    fixture_tmp=$(mktemp -d "${1}.prepare.XXXXXX")
    trap 'rm -rf -- "$fixture_tmp"' EXIT
}

fixture_verify() {
    local sum
    sum=$(sha256sum < "$2") && [[ ${sum%% *} == "$1" ]]
}

fixture_fetch() {
    local dest=$1 path=$2 digest=$3 base pass
    shift 3
    local partial=$fixture_tmp/${dest##*/}

    if fixture_verify "$digest" "$dest" 2>/dev/null; then
        return 0
    fi
    if [[ -e $dest || -L $dest ]]; then
        rm -f -- "$dest" || return
    fi

    for pass in 1 2; do
        for base; do
            if curl --fail --location --silent --show-error \
                --proto '=https' --proto-redir '=https' \
                --connect-timeout 10 --speed-limit 65536 --speed-time 20 \
                --max-time 300 --output "$partial" "$base/$path"; then
                if fixture_verify "$digest" "$partial"; then
                    mv -f -- "$partial" "$dest"
                    return
                fi
                printf 'SHA-256 mismatch: %s/%s (pass %s)\n' "$base" "$path" "$pass" >&2
            fi
        done
    done
    return 1
}

fixture_reap() {
    local pid candidate status=0
    local -A running=()
    # A finished slot can be refilled even when wait -n would skip its job
    # and block on another download. Keep the PID until its status is read.
    jobs -pr > "$fixture_tmp/running"
    while read -r candidate; do
        running[$candidate]=1
    done < "$fixture_tmp/running"
    for candidate in "${!fixture_pending[@]}"; do
        if [[ ! -v running[$candidate] ]]; then
            pid=$candidate
            wait "$pid" || status=$?
            break
        fi
    done
    if [[ ! -v pid ]]; then
        wait -n -p pid "${!fixture_pending[@]}" 2>/dev/null || status=$?
    fi
    if [[ ! -v pid ]]; then
        # Bash may have already collected short-lived jobs. Their statuses
        # remain available by PID even when wait -n has nothing left to reap.
        for pid in "${!fixture_pending[@]}"; do break; done
        status=0
        wait "$pid" || status=$?
    fi
    if ((status != 0)); then
        fixture_failures+=("${fixture_pending[$pid]}")
    fi
    unset 'fixture_pending[$pid]'
}

fixture_spawn() {
    if ((${#fixture_pending[@]} >= fixture_jobs)); then
        fixture_reap
    fi
    fixture_fetch "$@" &
    fixture_pending[$!]=$2
}

fixture_wait_all() {
    while ((${#fixture_pending[@]})); do
        fixture_reap
    done
    if ((${#fixture_failures[@]})); then
        printf 'Could not download or verify %s\n' "${fixture_failures[@]}" >&2
        return 1
    fi
}
