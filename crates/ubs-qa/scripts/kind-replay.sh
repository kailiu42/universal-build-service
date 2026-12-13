#!/usr/bin/env bash
# shellcheck source-path=SCRIPTDIR
# Run only against an isolated, disposable development cluster.
set -euo pipefail
umask 077
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)
cd "$root"
workspace=$root/target/compat/cluster
kind_dir=$workspace/kind
state=$kind_dir/.state
export KUBECONFIG=$state/kubeconfig
if [[ ${1:-} == up ]]; then
    clusters=$(kind get clusters)
    if [[ -e $workspace ]] || grep -Fxq ubs-dev <<<"$clusters"; then
        echo 'Refusing to reuse an existing kind directory or ubs-dev cluster' >&2
        exit 1
    fi
    mkdir -p "$kind_dir"
    ln -s "$root/deploy/helm" "$workspace/helm"
    cp -r deploy/kind/*.{sh,yaml,env} deploy/kind/{manifests,keycloak} "$kind_dir/"
    "$kind_dir/ubs-kind.sh" up
    docker inspect --format '{{.Id}}' ubs-dev-control-plane >"$workspace/node"
    exit 0
fi
[[ -s $workspace/node && $(<"$workspace/node") == "$(docker inspect --format '{{.Id}}' ubs-dev-control-plane)" ]] ||
    { echo 'Not a compatibility-owned cluster' >&2; exit 1; }
if [[ ${1:-} == down ]]; then
    "$kind_dir/ubs-kind.sh" down --purge
    rm -rf -- "$workspace"
    exit 0
fi
domain=$(<"$state/domain")
qa=crates/ubs-qa

if [[ ${1:-} == deploy ]]; then
    tag=${2:-smoke}
    "$kind_dir/ubs-kind.sh" load-image "ubs-admin:$tag" "ubs-api:$tag" "ubs-backend:$tag"
    args=()
    for role in migrations api dispatcher signer scheduler srcstore repostore; do
        args+=(--set-string "$role.image.tag=$tag")
    done
    "$kind_dir/ubs-kind.sh" deploy -f "$kind_dir/values-storage.yaml" \
        --set-string global.image.registry= "${args[@]}" \
        --set webui.enabled=false,api.replicas=1,dispatcher.replicas=1 \
        --set-string 'api.config.oidc.global_roles.admin[0]=ubs-admins' \
        --set scheduler.enabled=true --set-string 'scheduler.arches[0]=x86_64' \
        --set-string 'repostore.serviceAuth.allowedServiceAccounts[0]=system:serviceaccount:ubs:ubs-api' \
        --set-string 'networkPolicy.allow.repostore.components[0]=api' \
        --set-string "srcstore.shards[0].externalOrigin=https://storage.$domain:8443" \
        --set-string "repostore.shards[0].externalOrigin=https://storage.$domain:8443"
    kubectl -n ubs rollout status statefulset --timeout=300s
    kubectl -n ubs rollout status deployment --timeout=300s
    exit 0
fi
[[ ${1:-} == replay ]] || { echo 'Usage: kind-replay.sh up | deploy [tag] | replay | down' >&2; exit 2; }
work=$(mktemp -d)
cleanup() {
    if [[ -n ${forward:-} ]]; then
        kill "$forward" 2>/dev/null || true
        wait "$forward" 2>/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
kubectl -n ubs port-forward --address 127.0.0.1 svc/ubs-api :8080 >"$work/forward" &
forward=$!
for ((attempt=0; attempt<100; attempt++)); do
    port=$(sed -n 's/^Forwarding from 127\.0\.0\.1:\([0-9]*\) .*/\1/p' "$work/forward")
    [[ -z $port ]] || break
    kill -0 "$forward"
    sleep 0.1
done
[[ -n $port ]] || { echo 'API port-forward not ready' >&2; exit 1; }
export UBS_COMPAT_UBS_URL=http://127.0.0.1:$port

# Use the development realm's standard authorization-code flow. Neither the
# generated user passwords nor client credentials are passed on the command line.
# shellcheck source=/dev/null
source "$state/credentials.env"
# shellcheck source=kind-login.sh
source "$qa/scripts/kind-login.sh"
export UBS_COMPAT_UBS_TOKEN UBS_COMPAT_UBS_ALICE_TOKEN UBS_COMPAT_UBS_BOB_TOKEN
UBS_COMPAT_UBS_TOKEN=$(login admin "$UBS_ADMIN_PASSWORD" "$state" "$domain" "$work")
UBS_COMPAT_UBS_ALICE_TOKEN=$(login alice "$UBS_ALICE_PASSWORD" "$state" "$domain" "$work")
UBS_COMPAT_UBS_BOB_TOKEN=$(login bob "$UBS_BOB_PASSWORD" "$state" "$domain" "$work")
# Provision the user identities before the first cross-user metadata edit.
for token in "$UBS_COMPAT_UBS_TOKEN" "$UBS_COMPAT_UBS_ALICE_TOKEN" "$UBS_COMPAT_UBS_BOB_TOKEN"; do
    printf 'Authorization: Bearer %s\n' "$token" |
        curl --disable --fail --silent --show-error --noproxy '*' --max-time 20 \
            --header @- "$UBS_COMPAT_UBS_URL/source" -o /dev/null
done
target/debug/ubs-qa --report-dir target/compat/ubs-report replay \
    --target ubs-kind --suite smoke --suite p1 --recordings "$qa/recordings/upstream"
