#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../../.." && pwd)
state=$repo/deploy/kind/.state
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}
env_script=(bash "$here/env.sh")
kind_script=$repo/deploy/kind/ubs-kind.sh
domain=${UBS_DEV_DOMAIN:-ubs.localhost}
node=ubs-dev-control-plane

die() { printf 'worker-drain: %s\n' "$*" >&2; exit 1; }

owned_cluster() {
    local id
    [[ -s $state/kubeconfig && -s $UBS_E2E_WORK/private/cluster-owner ]] || return 1
    id=$("$engine" inspect --format '{{.Id}}' "$node") || return 1
    [[ $id == "$(<"$UBS_E2E_WORK/private/cluster-owner")" ]]
}

record_pods() {
    local ns=$1 component=$2 image=$3 count=$4
    kubectl -n "$ns" get pods -l "app.kubernetes.io/component=$component" -o json |
        jq -e --arg name "$component" --arg image "$image" --argjson count "$count" '
            [.items[] | select(.metadata.deletionTimestamp == null)
                | {pod: .metadata.name, uid: .metadata.uid, node: .spec.nodeName,
                    configured: (.spec.containers[] | select(.name == $name) | .image),
                    status: (.status.containerStatuses[] | select(.name == $name)
                        | {ready, imageID, containerID, restartCount})}]
            | select(length == $count and all(.[]; .configured == $image
                and .status.ready and (.status.imageID | length > 0)))
        ' >"$UBS_DRAIN_REPORT/$component-pods.json"
}

case ${1:-current} in
    protocol|lifecycle|db)
        owned_cluster || die 'refusing to act outside the run-owned cluster'
        export KUBECONFIG=$state/kubeconfig
        action=$1
        shift
        case $action in
            db)
                # shellcheck source=worker-drain-db.sh
                source "$here/worker-drain-db.sh"
                drain_db "$@"
                ;;
            protocol)
                # shellcheck source=worker-drain-protocol.sh
                source "$here/worker-drain-protocol.sh"
                drain_protocol "$@"
                ;;
            lifecycle)
                # shellcheck source=worker-drain-lifecycle.sh
                source "$here/worker-drain-lifecycle.sh"
                drain_lifecycle "$@"
                ;;
        esac
        exit
        ;;
    admin-login)
        exec "${env_script[@]}" "$@"
        ;;
    current|current-wire|current-wire-provider|current-process) mode=${1:-current} ;;
    pre-withdrawal|pre-disconnect|pre-exit)
        die 'historical comparisons require the intact launcher in a pinned legacy checkout'
        ;;
    *) die 'usage: worker-drain.sh [current|current-wire|current-wire-provider|current-process]' ;;
esac
[[ $# -le 1 ]] || die 'choose one matrix run'
expect_kvm=0
expect_boot=0
if [[ $mode == current || $mode == current-process ]]; then expect_kvm=1; fi
if (( expect_kvm )) || [[ $mode == current-wire-provider ||
    -n ${UBS_E2E_KVM_BOOT_RPM:-} || -n ${UBS_E2E_KVM_BOOT_SHA256:-} ]]; then
    [[ ${UBS_E2E_KVM_BOOT_RPM:-} == /* && -s $UBS_E2E_KVM_BOOT_RPM &&
       ${UBS_E2E_KVM_BOOT_SHA256:-} =~ ^[a-f0-9]{64}$ ]] ||
        die 'KVM provider qualification requires UBS_E2E_KVM_BOOT_RPM and UBS_E2E_KVM_BOOT_SHA256'
    expect_boot=1
else
    unset UBS_E2E_KVM_BOOT_RPM UBS_E2E_KVM_BOOT_SHA256
fi

cd -- "$repo"
clean_revision() {
    local current
    current=$(git status --porcelain=v1 --untracked-files=all)
    [[ -z $current ]] || die 'commit or set aside worktree changes before collecting revision evidence'
    [[ $(git rev-parse HEAD) == "$revision" ]] || die 'checkout revision changed during the matrix'
}
revision=$(git rev-parse HEAD)
tree=$(git rev-parse 'HEAD^{tree}')
clean_revision
clusters=$(kind get clusters)
if [[ -e $state ]] || grep -Fxq ubs-dev <<<"$clusters"; then
    die 'refusing to reuse an existing ubs-dev cluster or kind state'
fi

work_root=$(realpath -m -- "${UBS_E2E_WORK:-target/compat/worker-drain}")
mkdir -p -- "$work_root"
export UBS_E2E_WORK
UBS_E2E_WORK=$(mktemp -d "$work_root/$mode.XXXXXXXX")
export UBS_DRAIN_HOOK=$here/worker-drain.sh UBS_DRAIN_STATE=$state
export UBS_DRAIN_API=https://api.$domain:8443 UBS_DRAIN_CA=$state/ca.crt
export UBS_DRAIN_REPORT=$UBS_E2E_WORK/report
export UBS_DRAIN_EXPECT_BOOT=$expect_boot UBS_DRAIN_TOKEN_TTL=90 UBS_DRAIN_LEASE_SECONDS=60
mkdir -p -- "$UBS_DRAIN_REPORT" "$UBS_E2E_WORK/private"
printf 'Evidence: %s\n' "$UBS_DRAIN_REPORT"

pg_pid=
cluster_started=0
cleanup() {
    local rc=$1
    if ! (clean_revision); then rc=1; fi
    if [[ -n $pg_pid ]]; then
        kill "$pg_pid" 2>/dev/null || true
        wait "$pg_pid" 2>/dev/null || true
    fi
    if (( cluster_started )) && owned_cluster; then
        "${env_script[@]}" collect "$UBS_DRAIN_REPORT/cluster" || rc=1
        "${env_script[@]}" down || rc=1
    elif [[ -e $state ]]; then
        printf '%s\n' 'Kind startup did not establish ownership; inspect the failed startup before cleanup.' >&2
    fi
    rm -rf -- "$UBS_E2E_WORK/private"
    exit "$rc"
}
trap 'cleanup "$?"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

roles=(admin backend api publisher)
control_tag=drain-${revision:0:12}
control_values=$repo/deploy/kind
if (( expect_kvm )); then roles+=(worker); fi
printf 'test=%s\ntest_tree=%s\nworktree=clean\ncontrol=%s\nmode=%s\nprotocol_revision=4\n' \
    "$revision" "$tree" "$revision" "$mode" >"$UBS_DRAIN_REPORT/revisions.txt"
if (( expect_kvm )); then printf 'worker=%s\n' "$revision" >>"$UBS_DRAIN_REPORT/revisions.txt"; fi
cargo build --locked -p ubs-qa -p ubs-admin
target=$(cargo metadata --locked --no-deps --format-version 1 | jq -er .target_directory)
export UBS_DRAIN_QA_BIN=$target/debug/ubs-qa
export UBS_DRAIN_ADMIN_BIN=$target/debug/ubs-admin
"$kind_script" build-images "$control_tag" "${roles[@]}"
images=()
for role in "${roles[@]}"; do images+=("ubs-$role:$control_tag"); done
"$engine" image inspect --format '{{.RepoTags}} {{.Id}}' "${images[@]}" \
    >"$UBS_DRAIN_REPORT/images.txt"

# Do not inherit any alternate/multi-node QA topology.
unset UBS_E2E_P2_KIND_CONFIG
if UBS_E2E_EXPECT_KVM=$expect_kvm "${env_script[@]}" up 2>&1 | tee "$UBS_DRAIN_REPORT/startup.log"; then
    cluster_started=1
else
    # If startup got as far as writing a kubeconfig, its CA must belong to
    # this node before cleanup can remove a partially provisioned cluster.
    if owned_cluster &&
        kubectl --kubeconfig "$state/kubeconfig" config view --raw \
            -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' |
            base64 -d | cmp -s - <("$engine" exec "$node" cat /etc/kubernetes/pki/ca.crt); then
        cluster_started=1
    fi
    die 'kind startup failed'
fi
owned_cluster || die 'kind ownership verification failed'
export KUBECONFIG=$state/kubeconfig
bash "$UBS_DRAIN_HOOK" lifecycle prepare-idp
"$kind_script" load-image "${images[@]}"
route_args=()
if (( expect_kvm )); then
    # Keep the real worker's hostname unrouted until after the wire tests.
    "$kind_script" deploy-worker --set-string global.image.registry= \
        --set-string "worker.image.tag=$control_tag" \
        --set-string worker.config.worker.pool=qa-drain-build \
        --set worker.config.worker.slots=2 --set worker.config.worker.jobs=1 \
        --set-string worker.config.capacity.disk=48GiB
    kubectl -n ubs-workers set env daemonset/ubs-worker -c worker \
        RUST_LOG=info,ubs_worker::session=debug
    route_args+=(--set-string "routing.hosts.worker=drain-closed.$domain")
fi
sizing_args=()
for pool in qa-drain-protocol qa-drain-provider-vm qa-drain-provider-kvm qa-drain-provider-offer; do
    sizing=dispatcher.config.dispatcher.sizing.pools.$pool
    sizing_args+=(
        --set "$sizing.fixed_package_resources.cpu_request_millis=1000"
        --set "$sizing.fixed_package_resources.cpu_limit_millis=1000"
        --set "$sizing.fixed_package_resources.memory_bytes=8589934592"
    )
    if [[ $pool == qa-drain-provider-* ]]; then
        sizing_args+=(
            --set "$sizing.max_jobs=1"
            --set "$sizing.default_memory_bytes=8589934592"
            --set "$sizing.default_disk_bytes=21474836480"
        )
    fi
done
"$kind_script" deploy -f "$control_values/values-storage.yaml" -f "$control_values/values-build.yaml" \
    -f "$here/values-e2e.yaml" "${route_args[@]}" "${sizing_args[@]}" \
    --set-string global.image.registry= \
    --set-string "migrations.image.tag=$control_tag" --set-string "api.image.tag=$control_tag" \
    --set-string "dispatcher.image.tag=$control_tag" --set-string "scheduler.image.tag=$control_tag" \
    --set-string "signer.image.tag=$control_tag" --set-string "publisher.image.tag=$control_tag" \
    --set-string "srcstore.image.tag=$control_tag" --set-string "repostore.image.tag=$control_tag" \
    --set-string "srcstore.shards[0].externalOrigin=https://storage.$domain:8443" \
    --set-string "repostore.shards[0].externalOrigin=https://storage.$domain:8443" \
    --set dispatcher.replicas=2 \
    --set-string dispatcher.config.dispatcher.max_connection_age=10m \
    --set-string dispatcher.config.dispatcher.heartbeat_ttl=9s \
    --set-string "dispatcher.config.dispatcher.lease_duration=${UBS_DRAIN_LEASE_SECONDS}s"
kubectl -n ubs rollout status statefulset --timeout=300s
kubectl -n ubs rollout status deployment --timeout=300s
record_pods ubs dispatcher "ubs-backend:$control_tag" 2
record_pods ubs api "ubs-api:$control_tag" 1
kubectl -n ubs-deps get pods -l 'cnpg.io/cluster=ubs-pg,cnpg.io/instanceRole=primary' -o json |
    jq -er '[.items[] | select(.metadata.deletionTimestamp == null and .status.phase == "Running"
        and any(.status.containerStatuses[]?; .name == "postgres" and .ready))
        | .metadata.name] | select(length == 1) | .[0]' >"$UBS_E2E_WORK/private/postgres-pod"

# Port-forward only the owned cluster to a kernel-assigned loopback port.
# Do not put credentials in command arguments, logs, or saved read models.
forward=$UBS_E2E_WORK/private/postgres-forward.log
kubectl -n ubs-deps port-forward --address=127.0.0.1 service/ubs-pg-rw :5432 >"$forward" 2>&1 &
pg_pid=$!
port=
deadline=$((SECONDS+15))
until [[ $port =~ ^[0-9]+$ ]]; do
    port=$(sed -n 's/^Forwarding from 127\.0\.0\.1:\([0-9]*\) -> 5432$/\1/p' "$forward")
    [[ -n $port ]] && break
    (( SECONDS < deadline )) || die 'owned PostgreSQL port-forward did not become ready'
    sleep 0.1
done
password_file=$UBS_E2E_WORK/private/postgres-password
kubectl -n ubs-deps get secret ubs-pg-app -o jsonpath='{.data.password}' |
    base64 -d >"$password_file"
[[ -s $password_file ]] || die 'missing contained PostgreSQL password'
# The fixture CLI is the only client that mutates worker availability.
export UBS_DRAIN_ADMIN_CONFIG=$UBS_E2E_WORK/private/worker-admin.yaml
jq -n --arg url "postgresql://ubs@127.0.0.1:$port/ubs" --arg file "$password_file" \
    '{database: {url: $url, password_file: $file, ssl_mode: "require"}}' >"$UBS_DRAIN_ADMIN_CONFIG"
bash "$UBS_DRAIN_HOOK" lifecycle bootstrap

run_cases() {
    local filter=$1
    shift
    clean_revision
    printf 'cargo test --locked -p ubs-qa --test worker_drain -- --ignored --test-threads=1 %s %s\n' \
        "$filter" "$*" >>"$UBS_DRAIN_REPORT/commands.txt"
    cargo test --locked -p ubs-qa --test worker_drain -- \
        --ignored --test-threads=1 "$filter" "$@" 2>&1 | tee -a "$UBS_DRAIN_REPORT/tests.log"
}

test_status=0
case $mode in
    current-wire|current-wire-provider)
        if (( expect_boot )); then
            run_cases protocol::
        else
            printf '%s\n' 'KVM provider policy case not run (no pinned kernel-ubs RPM).' |
                tee -a "$UBS_DRAIN_REPORT/tests.log"
            run_cases protocol:: --skip protocol::provider::kvm_policy_rejects_podman_normal_pod_and_kata
        fi
        exit
        ;;
    # Wire work is confined to dedicated pools.
    current) run_cases protocol:: || test_status=$? ;;
esac

deadline=$((SECONDS + UBS_DRAIN_LEASE_SECONDS + 30))
until [[ $(bash "$UBS_DRAIN_HOOK" db wire-clean) == true ]]; do
    (( SECONDS < deadline )) || die 'wire projects or live wire leases remain before opening the worker route'
    sleep 1
done
printf 'true\n' >"$UBS_DRAIN_REPORT/wire-clean-before-worker.json"

[[ $(bash "$UBS_DRAIN_HOOK" db generation "$node") == null ]] ||
    die 'the real worker registered before its route was opened'
route=$(kubectl -n ubs get grpcroutes -l app.kubernetes.io/component=dispatcher -o json |
    jq -er --arg hostname "drain-closed.$domain" '
        [.items[] | select(.spec.hostnames == [$hostname]) | .metadata.name]
        | select(length == 1) | .[0]')
kubectl -n ubs patch grpcroute "$route" --type merge \
    --patch "$(jq -cn --arg hostname "worker.$domain" '{spec: {hostnames: [$hostname]}}')" >/dev/null
kubectl -n ubs-workers rollout status daemonset/ubs-worker --timeout=300s
record_pods ubs-workers worker "ubs-worker:$control_tag" 1
run_cases lifecycle::management_exit_after_report --exact || test_status=$?
run_cases lifecycle:: --skip lifecycle::management_exit_after_report || test_status=$?
exit "$test_status"
