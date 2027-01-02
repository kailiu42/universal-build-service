#!/usr/bin/env bash
# shellcheck source-path=SCRIPTDIR
set -Eeuo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../../.." && pwd)
kind_script=$repo/deploy/kind/ubs-kind.sh
state=$repo/deploy/kind/.state
work=${UBS_E2E_WORK:-$repo/target/compat/e2e}
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}
domain=${UBS_DEV_DOMAIN:-ubs.localhost}
worker=${UBS_E2E_WORKER:-kvm}
case $worker in
    kvm|podman) ;;
    *) printf 'Unknown UBS_E2E_WORKER: %s\n' "$worker" >&2; exit 2 ;;
esac
# shellcheck source=../scripts/kind-native-kvm.sh
source "$here/../scripts/kind-native-kvm.sh"

podman_worker() { bash "$here/podman-worker.sh" "$@"; }

fetch() {
    local url=$1 hash=$2 out=$3
    curl --fail --silent --show-error --location "$url" -o "$out"
    printf '%s  %s\n' "$hash" "$out" | sha256sum --check --status
}

tools() (
    local bin=$work/bin tmp
    if [[ $worker == podman ]]; then
        podman_worker host-check
    fi
    mkdir -p "$bin"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    fetch https://github.com/kubernetes-sigs/kind/releases/download/v0.33.0/kind-linux-amd64 \
        aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d "$bin/kind"
    fetch https://dl.k8s.io/release/v1.36.0/bin/linux/amd64/kubectl \
        123d8c8844f46b1244c547fffb3c17180c0c26dac9890589fe7e67763298748e "$bin/kubectl"
    fetch https://get.helm.sh/helm-v4.3.3-linux-amd64.tar.gz \
        6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656 "$tmp/helm.tgz"
    tar -xzf "$tmp/helm.tgz" -C "$tmp"
    install -m 755 "$tmp/linux-amd64/helm" "$bin/helm"
    chmod 755 "$bin/kind" "$bin/kubectl"
)

images() {
    local -a targets=(admin backend api publisher)
    if [[ $worker == kvm ]]; then
        targets+=(worker)
    fi
    if [[ -n ${UBS_E2E_P2_RUNNER_VALUES:-} ]]; then
        targets+=(webui)
    fi
    "$kind_script" build-images smoke "${targets[@]}"
    if [[ $worker == podman ]]; then
        podman_worker image
    fi
}

up() {
    local clusters result=0 id
    if [[ $worker == podman ]]; then
        podman_worker host-check
    elif [[ ${UBS_E2E_EXPECT_KVM:-1} == 1 ]]; then
        kind_kvm_host
    fi
    clusters=$(kind get clusters)
    if [[ -e $state ]] || grep -Fxq ubs-dev <<<"$clusters"; then
        printf '%s\n' 'Refusing to reuse an existing ubs-dev cluster or kind state.' >&2
        return 1
    fi
    mkdir -p "$work/private"
    printf 'no-cluster\n' >"$work/private/cluster-owner"
    if [[ -n ${UBS_E2E_P2_KIND_CONFIG:-} ]]; then
        # Preserve kind's managed state and ownership checks, but allow a
        # separately prepared topology to provide dedicated runtime nodes.
        mkdir -p "$state"
        printf '%s\n' "$engine" >"$state/provider"
        (
            # shellcheck source=/dev/null
            source "$repo/deploy/kind/versions.env"
            kind create cluster --name ubs-dev --image "$KIND_NODE_IMAGE" \
                --config "$UBS_E2E_P2_KIND_CONFIG" --kubeconfig "$state/kubeconfig" --wait 180s
        ) || result=$?
    fi
    if (( result == 0 )); then
        "$kind_script" up || result=$?
    fi
    id=$("$engine" inspect --format '{{.Id}}' ubs-dev-control-plane 2>/dev/null || true)
    [[ -z $id ]] || printf '%s\n' "$id" >"$work/private/cluster-owner"
    (( result == 0 )) || return "$result"
    [[ -n $id ]] || { printf '%s\n' 'Cannot identify the new kind node.' >&2; return 1; }
    # The generated credentials file is private and contains shell-safe hex values.
    sed -n 's/^UBS_CI_SECRET=//p' "$state/credentials.env" >"$work/private/client-secret"
    [[ -s $work/private/client-secret ]]
}

owned_cluster() {
    local owner id clusters
    [[ -s $work/private/cluster-owner ]] || return 1
    owner=$(<"$work/private/cluster-owner")
    id=$("$engine" inspect --format '{{.Id}}' ubs-dev-control-plane 2>/dev/null || true)
    if [[ -n $id ]]; then
        [[ $owner == "$id" ]]
    else
        [[ $owner == no-cluster ]] || return 1
        clusters=$(kind get clusters) || return 1
        if grep -Fxq ubs-dev <<<"$clusters"; then return 1; fi
    fi
}

kind_login() {
    # Only the harness consumes this pipe. Never print the token to a terminal.
    [[ -p /dev/stdout && -s $state/kubeconfig ]] && owned_cluster || exit 1
    local login_domain
    login_domain=$(<"$state/domain")
    [[ $1 == "https://api.$login_domain:8443" ]] || exit 1
    scratch=$(mktemp -d "$work/private/login.XXXXXXXX")
    trap 'rm -rf "$scratch"' EXIT
    # shellcheck source=/dev/null
    source "$state/credentials.env"
    # shellcheck source=../scripts/kind-login.sh
    source "$here/../scripts/kind-login.sh"
    case $2 in
        admin-login) login admin "$UBS_ADMIN_PASSWORD" "$state" "$login_domain" "$scratch" ;;
        writer-login) login alice "$UBS_ALICE_PASSWORD" "$state" "$login_domain" "$scratch" ;;
        reader-login) login bob "$UBS_BOB_PASSWORD" "$state" "$login_domain" "$scratch" ;;
    esac
}

p2_source_url() {
    sed -n 's/^Source0: //p' "$here/../scenarios/p2-source/data/services/chain.spec"
}

p2_trigger_key() {
    local name=ubs-e2e-trigger-key existing
    existing=$(kubectl -n ubs get secret "$name" --ignore-not-found -o name)
    if [[ -z $existing ]]; then
        openssl rand -base64 32 |
            kubectl -n ubs create secret generic "$name" --from-file=key=/dev/stdin >/dev/null
    fi
}

deploy() {
    owned_cluster || { printf '%s\n' 'Not an e2e-owned cluster.' >&2; return 1; }
    export KUBECONFIG=$state/kubeconfig
    local -a worker_args=() sizing_args=()
    if [[ $worker == kvm ]]; then
        local nodes node
        nodes=$(kubectl get nodes -l ubs.dev/worker=true \
            -o jsonpath='{range .items[*]}{.metadata.name}{"\n"}{end}')
        local -a worker_nodes=(ubs-dev-control-plane)
        while IFS= read -r node; do
            if [[ -n $node && $node != ubs-dev-control-plane ]]; then
                worker_nodes+=("$node")
            fi
        done <<<"$nodes"
        kind_kvm_nodes "$engine" "${worker_nodes[@]}"
        worker_args=(
            --set-string "worker.config.worker.pool=${UBS_E2E_KVM_POOL:-qa-kvm}"
            --set "worker.config.worker.slots=${UBS_E2E_KVM_SLOTS:-1}"
        )
    else
        local sizing=dispatcher.config.dispatcher.sizing.pools.qa-podman
        sizing_args=(
            --set "$sizing.max_jobs=2"
            --set "$sizing.default_memory_bytes=2147483648"
            --set "$sizing.default_disk_bytes=4294967296"
        )
    fi
    local -a p2_args=()
    local -a local_images=(ubs-admin:smoke ubs-backend:smoke ubs-api:smoke ubs-publisher:smoke)
    local p2_url registry='' image
    if [[ -n ${UBS_E2E_P2_RUNNER_VALUES:-} ]]; then
        # This overlay is supplied by the owner of the verified sandbox. Stock
        # kind cannot attest to a dedicated, isolated source-service runtime.
        p2_url=${UBS_E2E_P2_SOURCE_URL:-$(p2_source_url)}
        if [[ ! $p2_url =~ ^(https://[a-zA-Z0-9.-]+(:[0-9]+)?)(/[^?\#]*)?/service-input\.tar$ ]]; then
            printf '%s\n' 'P2 fixture URL must be HTTPS and end in /service-input.tar.' >&2
            return 1
        fi
        p2_args=(-f "$UBS_E2E_P2_RUNNER_VALUES"
            --set webui.enabled=true --set-string webui.image.tag=smoke
            --set serviceRunner.enabled=true --set serviceRunner.proxy.enabled=true
            --set-string 'serviceRunner.proxy.allowedOrigins[0]=https://raw.githubusercontent.com')
        if [[ ${BASH_REMATCH[1]} != https://raw.githubusercontent.com ]]; then
            p2_args+=(--set-string "serviceRunner.proxy.allowedOrigins[1]=${BASH_REMATCH[1]}")
        fi
        p2_args+=(--set-string api.config.trigger_tokens.active_kid=e2e
            --set-string 'api.config.trigger_tokens.keys[0].kid=e2e'
            --set-string 'api.config.trigger_tokens.keys[0].key_file=/etc/ubs/secrets/e2e-trigger/key')
        p2_trigger_key
        # The controller image must use a fully qualified registry and a
        # digest. Preload the locally built API/backend images at the same
        # registry prefix so live QA still uses the checkout for these roles.
        registry=${UBS_E2E_P2_IMAGE_REGISTRY:-${UBS_IMAGE_REGISTRY:-$(awk '/^    registry: / {print $2; exit}' "$repo/deploy/helm/ubs/values.yaml")}}
        local_images+=(ubs-webui:smoke)
        for image in "${!local_images[@]}"; do
            "$engine" tag "${local_images[image]}" "$registry/${local_images[image]}"
            local_images[image]=$registry/${local_images[image]}
        done
    fi
    if [[ $worker == kvm ]]; then
        local_images+=(ubs-worker:smoke)
    fi
    "$kind_script" load-image "${local_images[@]}"
    "$kind_script" deploy -f "$repo/deploy/kind/values-storage.yaml" \
        -f "$repo/deploy/kind/values-build.yaml" -f "$here/values-e2e.yaml" \
        "${p2_args[@]}" "${sizing_args[@]}" \
        --set-string "global.image.registry=$registry" \
        --set-string migrations.image.tag=smoke --set-string api.image.tag=smoke \
        --set-string dispatcher.image.tag=smoke --set-string scheduler.image.tag=smoke \
        --set-string signer.image.tag=smoke --set-string publisher.image.tag=smoke \
        --set-string srcstore.image.tag=smoke --set-string repostore.image.tag=smoke \
        --set-string "srcstore.shards[0].externalOrigin=https://storage.$domain:8443" \
        --set-string "repostore.shards[0].externalOrigin=https://storage.$domain:8443"
    if [[ -n ${UBS_E2E_P2_RUNNER_VALUES:-} ]]; then
        # The chart has no trigger-key volume setting. Project the independent
        # key only into the disposable API deployment, readable by its fsGroup.
        kubectl -n ubs patch deployment ubs-api --type strategic --patch \
            '{"spec":{"template":{"spec":{"containers":[{"name":"api","volumeMounts":[{"name":"e2e-trigger","mountPath":"/etc/ubs/secrets/e2e-trigger","readOnly":true}]}],"volumes":[{"name":"e2e-trigger","secret":{"secretName":"ubs-e2e-trigger-key","defaultMode":288}}]}}}}' >/dev/null
    fi
    if [[ $worker == kvm ]]; then
        "$kind_script" deploy-worker --set-string global.image.registry= --set-string worker.image.tag=smoke \
            "${worker_args[@]}"
    fi
    kubectl -n ubs rollout status statefulset --timeout=300s
    kubectl -n ubs rollout status deployment --timeout=300s
    if [[ $worker == kvm ]]; then
        kubectl -n ubs-workers rollout status daemonset/ubs-worker --timeout=300s
    else
        # The lane starts its own host worker after the control plane is ready.
        kubectl -n ubs wait \
            --for='jsonpath={.status.parents[0].conditions[?(@.type=="Accepted")].status}=True' \
            grpcroute --all --timeout=120s
    fi
}

redact() {
    local -a secrets=()
    [[ ! -f $state/credentials.env ]] || secrets+=("$state/credentials.env")
    # Stream through the filter before writing to the report. In particular,
    # the worker's storage grants are not JWTs.
    awk '
        FILENAME != "-" {
            sub(/^[^=]+=/, "")
            if ($0 ~ /^[[:xdigit:]]+$/) {
                secrets[++n] = $0
            }
            next
        }
        { for (i = 1; i <= n; ++i) gsub(secrets[i], "[REDACTED]"); print }
    ' "${secrets[@]}" - |
        sed -E \
            -e 's/eyJ[A-Za-z0-9_-]+[.][A-Za-z0-9_-]+[.][A-Za-z0-9_-]+/[REDACTED]/g' \
            -e 's/ubscap[.][A-Za-z0-9._-]+/[REDACTED]/g' \
            -e 's/(Bearer |Basic )[A-Za-z0-9._+\/=-]+/\1[REDACTED]/gi'
}

collect() {
    local out=${1:-$work/report/cluster} ns pod
    mkdir -p "$out"
    owned_cluster || return 0
    export KUBECONFIG=$state/kubeconfig
    [[ -s $KUBECONFIG ]] || return 0
    for ns in ubs ubs-workers ubs-deps kube-system cnpg-system; do
        { kubectl -n "$ns" get pods -o wide 2>&1 || true; } | redact >"$out/$ns-pods.txt"
        { kubectl -n "$ns" get events --sort-by=.lastTimestamp 2>&1 || true; } | redact >"$out/$ns-events.txt"
        { kubectl -n "$ns" describe pods 2>&1 || true; } | redact >"$out/$ns-describe.txt"
        while IFS= read -r pod; do
            [[ -n $pod ]] || continue
            { kubectl -n "$ns" logs "$pod" --all-containers --prefix --tail=2000 2>&1 || true; } |
                redact >"$out/$ns-${pod#pod/}.log"
        done < <(kubectl -n "$ns" get pods -o name 2>/dev/null || true)
    done
}

case ${1:-} in
    admin-login|writer-login|reader-login) kind_login "$2" "$1" ;;
    tools|images|up|deploy) "$1" ;;
    p2-source-url) p2_source_url ;;
    redact) redact ;; # Internal filter for podman-worker.sh.
    collect) shift; collect "$@" ;;
    down)
        if [[ $worker == podman ]]; then
            podman_worker down
        fi
        if owned_cluster; then
            "$kind_script" down --purge
            rm -f "$work/private/cluster-owner" "$work/private/client-secret"
        else
            printf '%s\n' 'No e2e-owned cluster to remove.' >&2
        fi
        ;;
    *) printf 'Usage: %s {tools|images|up|deploy|p2-source-url|collect [DIR]|down}\n' "$0" >&2; exit 2 ;;
esac
