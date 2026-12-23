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

fetch() {
    local url=$1 hash=$2 out=$3
    curl --fail --silent --show-error --location "$url" -o "$out"
    printf '%s  %s\n' "$hash" "$out" | sha256sum --check --status
}

tools() (
    local bin=$work/bin tmp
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
    # Ubuntu's python3-rpm provides the native bindings used by the rpm shim.
    python3 -m venv "$work/venv"
    "$work/venv/bin/pip" install --require-hashes -r "$here/upstream-osc/requirements.txt"
    local site
    site=$("$work/venv/bin/python" -c 'import sysconfig; print(sysconfig.get_path("purelib"))')
    printf '%s\n' /usr/lib/python3/dist-packages >"$site/ubs-system-rpm.pth"
)

images() {
    "$kind_script" build-images smoke admin backend api publisher worker
    if [[ -n ${UBS_E2E_P2_RUNNER_VALUES:-} ]]; then
        "$kind_script" build-images smoke webui
    fi
}

up() {
    local clusters result=0 id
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

allow_containers() {
    local api=$1 kind_domain
    shift
    if ! owned_cluster || [[ ! -s $state/kubeconfig || ! -s $state/domain ]]; then
        printf '%s\n' 'Refusing to change policy outside an e2e-owned kind cluster.' >&2
        return 1
    fi
    kind_domain=$(<"$state/domain")
    if [[ $api != "https://api.$kind_domain:8443" ]]; then
        printf '%s\n' 'The e2e API does not match the managed kind cluster.' >&2
        return 1
    fi
    "$kind_script" allow-containers "$@"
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
    local -a p2_args=()
    local -a sizing_args=() sizing_worker=()
    local -a local_images=(ubs-admin:smoke ubs-backend:smoke ubs-api:smoke ubs-publisher:smoke)
    local p2_url registry='' image
    if [[ ${UBS_E2E_SIZING:-0} == 1 ]]; then
        [[ -z ${UBS_E2E_P2_RUNNER_VALUES:-} ]] || return 1
        sizing_args=(-f "$here/values-sizing.yaml")
        sizing_worker=(
            --set-string worker.config.worker.pool=qa-sizing
            --set worker.config.worker.slots=1 --set worker.config.worker.jobs=1
            --set worker.config.capacity.cpu_millis=2000
            --set worker.config.capacity.memory=1536
            --set worker.config.capacity.disk=2048
            --set worker.config.cache.size=268435456
        )
    fi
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
    "$kind_script" load-image "${local_images[@]}" ubs-worker:smoke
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
    "$kind_script" deploy-worker --set-string global.image.registry= --set-string worker.image.tag=smoke \
        "${sizing_worker[@]}"
    kubectl -n ubs rollout status statefulset --timeout=300s
    kubectl -n ubs rollout status deployment --timeout=300s
    kubectl -n ubs-workers rollout status daemonset/ubs-worker --timeout=300s
}

sizing() {
    local api=$1 action=$2 value=${3:-} kind_domain
    if [[ ${UBS_E2E_SIZING:-0} != 1 || ! -s $state/kubeconfig || ! -s $state/domain ]] ||
        ! owned_cluster; then
        printf '%s\n' 'Not an e2e-owned sizing cluster.' >&2
        return 1
    fi
    kind_domain=$(<"$state/domain")
    [[ $api == "https://api.$kind_domain:8443" ]] || return 1
    export KUBECONFIG=$state/kubeconfig
    case $action in
        mode)
            case $value in off|shadow|enforce) ;; *) return 2 ;; esac
            helm -n ubs upgrade ubs "$repo/deploy/helm/ubs" --reuse-values \
                --set-string "dispatcher.config.dispatcher.sizing.pools.qa-sizing.mode=$value"
            kubectl -n ubs rollout status deployment/ubs-dispatcher --timeout=300s
            ;;
        disk-signal)
            case $value in first|next) ;; *) return 2 ;; esac
            kubectl -n ubs-workers exec -i ds/ubs-worker -c worker -- sh -se -- "$value" <<'SCRIPT'
set -- "$1" /var/lib/ubs-worker/roots/*/.mount/tmp/ubs-sizing-disk-ready
[ "$#" -eq 2 ] || exit 1
[ -f "$2" ] && [ ! -L "$2" ] || exit 1
slot=${2%/.mount/tmp/ubs-sizing-disk-ready}
recipe=$(cat "$slot/.podman-recipe")
case $recipe in _service:ubs-*:*.spec) ;; *) exit 1 ;; esac
name=build_$(printf '%s' "$recipe" | tr : -)
pid=$(nsenter --mount="$slot/.podman-mount-ns" --cgroup="$slot/.podman-cgroup-ns" \
    -- podman inspect --format '{{.State.Pid}}' "$name")
case $pid in ''|0|*[!0-9]*) exit 1 ;; esac
# obs-build can remount /dev/shm without the engine's configured size. Put
# the probe's private tmpfs in the build container's own mount namespace.
nsenter --target "$pid" --mount --root -- /usr/bin/mount -t tmpfs \
    -o size=64M,mode=1777,nodev,nosuid,noexec ubs-sizing /tmp/ubs-sizing-volume
mv -- "$2" "${2%ready}$1"
SCRIPT
            ;;
        old-worker) bash "$here/sizing-protocol.sh" switch old-worker ;;
        restore-worker) bash "$here/sizing-protocol.sh" restore old-worker ;;
        refresh-scheduler)
            kubectl -n ubs rollout restart deployment -l app.kubernetes.io/component=scheduler
            kubectl -n ubs rollout status deployment -l app.kubernetes.io/component=scheduler --timeout=300s
            ;;
        *) return 2 ;;
    esac
}

collect() {
    local out=${1:-$work/report/cluster} ns pod secret
    mkdir -p "$out"
    owned_cluster || return 0
    export KUBECONFIG=$state/kubeconfig
    [[ -s $KUBECONFIG ]] || return 0
    for ns in ubs ubs-workers ubs-deps kube-system cnpg-system; do
        kubectl -n "$ns" get pods -o wide >"$out/$ns-pods.txt" 2>&1 || true
        kubectl -n "$ns" get events --sort-by=.lastTimestamp >"$out/$ns-events.txt" 2>&1 || true
        kubectl -n "$ns" describe pods >"$out/$ns-describe.txt" 2>&1 || true
        while IFS= read -r pod; do
            [[ -n $pod ]] || continue
            kubectl -n "$ns" logs "$pod" --all-containers --prefix --tail=2000 \
                >"$out/$ns-${pod#pod/}.log" 2>&1 || true
        done < <(kubectl -n "$ns" get pods -o name 2>/dev/null || true)
    done
    if [[ -f $state/credentials.env ]]; then
        while IFS='=' read -r _ secret; do
            [[ -z $secret ]] || sed -i "s/$secret/[REDACTED]/g" "$out"/*
        done <"$state/credentials.env"
    fi
    sed -i -E 's/eyJ[A-Za-z0-9_-]+[.][A-Za-z0-9_-]+[.][A-Za-z0-9_-]+/[REDACTED]/g' "$out"/*
}

case ${1:-} in
    admin-login|writer-login|reader-login) kind_login "$2" "$1" ;;
    allow-containers) shift; allow_containers "$@" ;;
    sizing) shift; sizing "$@" ;;
    sizing-protocol-switch) sizing "$2" old-worker ;;
    tools|images|up|deploy) "$1" ;;
    p2-source-url) p2_source_url ;;
    collect) shift; collect "$@" ;;
    down)
        if owned_cluster; then
            "$kind_script" down --purge
            rm -f "$work/private/cluster-owner" "$work/private/client-secret"
        else
            printf '%s\n' 'No e2e-owned cluster to remove.' >&2
        fi
        ;;
    *) printf 'Usage: %s {tools|images|up|deploy|allow-containers API PROJECT...|p2-source-url|collect [DIR]|down}\n' "$0" >&2; exit 2 ;;
esac
