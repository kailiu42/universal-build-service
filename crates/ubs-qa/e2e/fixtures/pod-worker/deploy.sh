#!/usr/bin/env bash
# shellcheck source-path=SCRIPTDIR
set -Eeuo pipefail
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd -- "$here/../../../../.." && pwd -P)
kind=$repo/deploy/kind

die() { printf 'pod-worker deploy: %s\n' "$*" >&2; exit 1; }
k() { kubectl --kubeconfig "$work/kubeconfig" "$@"; }
h() { helm --kubeconfig "$work/kubeconfig" "$@"; }
vm() { bash "$here/vm.sh" "$@"; }

[[ $# == 2 ]] || die 'use deploy.sh WORK userns|kata'
work=$(cd -- "$1" && pwd -P)
mode=$2
case $mode in userns|kata) ;; *) die 'mode must be userns or kata' ;; esac
case $work in
    "$repo"/target/*) ;; # Excluded from the Docker context.
    "$repo"|"$repo"/*) die 'keep the private VM workspace outside the checkout or below target/' ;;
esac
for tool in crane curl docker envsubst git helm jq kubectl openssl sha256sum tar; do
    command -v "$tool" >/dev/null || die "missing $tool"
done
[[ -s $work/kubeconfig && -s $work/nodes.env ]] || die 'missing disposable VM kubeconfig or node metadata'
# shellcheck source=/dev/null
source "$work/nodes.env"
[[ $BUILD_MODE == "$mode" ]] || die 'VM mode does not match the requested Job mode'
provider=(--set-string "podWorker.config.kubernetes.mode=$mode")
if [[ $mode == kata ]]; then
    [[ ${KATA_RUNTIME_CLASS:-} =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$ ]] ||
        die 'Kata requires a DNS-label RuntimeClass name'
    provider+=(--set-string "podWorker.config.kubernetes.runtime_class=$KATA_RUNTIME_CLASS")
    k get runtimeclass "$KATA_RUNTIME_CLASS" >/dev/null
fi
# shellcheck source=/dev/null
source "$kind/versions.env"
[[ $(k config view --minify -o jsonpath='{.clusters[0].cluster.server}') =~ ^https://127\.0\.0\.1:[0-9]+$ ]] ||
    die 'the disposable kubeconfig must use the VM loopback tunnel'
nodes=$(k get nodes -o json)
jq -e --arg control "$CONTROL_NODE" --arg build "$BUILD_NODE" '
    (.items | length == 2)
    and ([.items[] | select(.metadata.labels["ubs.io.node-restriction.kubernetes.io/qa-control"] == "true") | .metadata.name] == [$control])
    and ([.items[] | select(.metadata.labels["ubs.io.node-restriction.kubernetes.io/build"] == "true") | .metadata.name] == [$build])
    and all(.items[]; .metadata.labels["kubernetes.io/arch"] == "amd64" and
        any(.status.conditions[]; .type == "Ready" and .status == "True"))
' <<<"$nodes" >/dev/null || die 'expected one ready trusted x86_64 node and one distinct ready x86_64 build node'
[[ $CONTROL_NODE != "$BUILD_NODE" && $STORAGE_IP != "$CONTROL_IP" && $STORAGE_IP != "$BUILD_IP" ]] ||
    die 'control, build and storage must be distinct'
existing=$(k get ns ubs ubs-deps cnpg-system ubs-builds --ignore-not-found -o name)
[[ -z $existing ]] ||
    die 'refusing to redeploy on an existing UBS stack'
gateway_chart=$(k -n kube-system get helmchart gateway-api-crd --ignore-not-found -o name)
[[ -z $gateway_chart ]] ||
    die 'K3s packaged Gateway API addon is present; create fresh VMs with vm.sh up instead of reusing this cluster'
control_cidr=$(jq -er --arg control "$CONTROL_NODE" '
    .items[] | select(.metadata.name == $control) | .spec.podCIDR | select(type == "string" and length > 0)
' <<<"$nodes")

domain=qa-pod-worker.localhost
storage_host=storage.qa-pod-worker.test
issuer=https://id.$domain:8443/realms/ubs
registry=ubs-qa.invalid/local
tag=qa-local

# Never send the build context to a remote builder or publish any images.
[[ -z ${DOCKER_HOST:-} || $DOCKER_HOST == unix:///* ]] || die 'Docker must use a local Unix socket'
builder_info=$(docker buildx inspect) || die 'select a local Buildx builder with OCI export support'
builder=$(awk '$1 == "Name:" {print $2; exit}' <<<"$builder_info")
driver=$(awk '$1 == "Driver:" {print $2; exit}' <<<"$builder_info")
mapfile -t endpoints < <(awk '$1 == "Endpoint:" {print $2}' <<<"$builder_info")
[[ -n $builder && ($driver == docker || $driver == docker-container) && ${#endpoints[@]} == 1 ]] ||
    die 'select a single-node local Docker or docker-container Buildx builder'
endpoint=${endpoints[0]}
if [[ $endpoint != unix:///* ]]; then
    endpoint=$(docker context inspect "$endpoint" --format '{{.Endpoints.docker.Host}}')
fi
[[ $endpoint == unix:///* ]] || die 'Buildx must use a local Unix socket'

mkdir -p "$work/private"
state=$(mktemp -d "$work/private/deploy.XXXXXXXX")
trap 'rm -rf -- "$state"' EXIT
secret_stream() { k apply --server-side --field-manager=ubs-qa-deploy -f - >/dev/null; }
secret_file() {
    local ns=$1 name=$2
    shift 2
    k -n "$ns" create secret generic "$name" "$@" --dry-run=client -o yaml | secret_stream
}
copy_dependency_secret() {
    k -n ubs-deps get secret "$1" -o json |
        jq '{apiVersion, kind, type, data, metadata: {name: .metadata.name, namespace: "ubs"}}' |
        secret_stream
}
download() {
    local url=$1 hash=$2 path=$3
    curl --fail --silent --show-error --location --max-time 120 "$url" -o "$path"
    printf '%s  %s\n' "$hash" "$path" | sha256sum --check --status ||
        die "checksum mismatch: $url"
}

import_image() {
    local node=$1 archive=$2 ref=$3
    local guest=/home/ubuntu/ubs-qa-image.tar
    shift 3
    vm put "$work" "$node" "$archive" "$guest"
    vm ssh "$work" "$node" sudo k3s ctr -n k8s.io images import --local \
        --platform linux/amd64 "$@" "$guest" >&2
    vm ssh "$work" "$node" rm -- "$guest"
    vm ssh "$work" "$node" sudo k3s crictl inspecti "$ref" >/dev/null ||
        die "$ref is not available to CRI on $node"
}

pull_dependency() {
    local image=$1 tagged=${1%@*} digest ref layout archive
    [[ $image =~ @sha256:[a-f0-9]{64}$ ]] || die "dependency is not pinned: $image"
    layout=$state/layout
    archive=$state/image.tar
    # Download only the amd64 descriptor selected by the digest-pinned upstream reference.
    crane pull --platform linux/amd64 --format oci "$image" "$layout"
    digest=$(jq -er '.manifests | select(length == 1) | .[0].digest' "$layout/index.json")
    [[ $digest =~ ^sha256:[a-f0-9]{64}$ ]] || die 'invalid dependency descriptor'
    ref=${tagged%:*}@$digest
    jq -e --arg ref "$ref" '
        .manifests[0].annotations["io.containerd.image.name"] = $ref
    ' "$layout/index.json" >"$layout/index.new"
    mv "$layout/index.new" "$layout/index.json"
    tar -cf "$archive" -C "$layout" index.json oci-layout blobs
    import_image control "$archive" "$ref"
    rm -rf -- "$layout" "$archive"
    # CNPG uses the version in the original PostgreSQL tag.
    printf '%s@%s\n' "$tagged" "$digest"
}

printf '%s\n' 'Building and importing checkout images on the disposable nodes' >&2
revision=$(git -C "$repo" rev-parse HEAD)
declare -A digests=()
for target in admin api backend publisher webui pod-worker; do
    base=$registry/ubs-$target
    archive=$state/local.tar
    docker buildx build --builder "$builder" --platform linux/amd64 --provenance=false --sbom=false \
        --build-arg "UBS_GIT_COMMIT=${revision:0:12}" --target "$target" \
        -f "$repo/deploy/container/Containerfile" \
        --output "type=oci,name=$base:$tag,dest=$archive" "$repo"
    # Keep the OCI index bytes as the immutable image target. This works with
    # both single-manifest and index-producing versions of the OCI exporter.
    sum=$(tar -xOf "$archive" index.json | sha256sum)
    digests[$target]=sha256:${sum%% *}
    ref=$base@${digests[$target]}
    import_image control "$archive" "$ref" --index-name "$ref"
    if [[ $target == pod-worker ]]; then
        import_image build "$archive" "$ref" --index-name "$ref"
    fi
    rm -- "$archive"
done

printf '%s\n' 'Importing pinned dependency images on the trusted node' >&2
traefik_image=$(pull_dependency "docker.io/library/traefik:v3.8.1@$TRAEFIK_IMAGE_DIGEST")
CNPG_OPERATOR_IMAGE=$(pull_dependency "$CNPG_OPERATOR_IMAGE")
POSTGRES_IMAGE=$(pull_dependency "$POSTGRES_IMAGE")
VALKEY_IMAGE=$(pull_dependency "$VALKEY_IMAGE")
KEYCLOAK_IMAGE=$(pull_dependency "$KEYCLOAK_IMAGE")
render() {
    sed -e "s|@@DOMAIN@@|$domain|g" -e "s|@@STORAGE_HOST@@|$storage_host|g" \
        -e "s|@@POSTGRES_IMAGE@@|$POSTGRES_IMAGE|g" \
        -e "s|@@VALKEY_IMAGE@@|$VALKEY_IMAGE|g" \
        -e "s|@@KEYCLOAK_IMAGE@@|$KEYCLOAK_IMAGE|g" "$1"
}

printf '%s\n' 'Preparing trusted namespaces and short-lived QA credentials' >&2
k create namespace ubs
k create namespace ubs-deps
k label namespace ubs pod-security.kubernetes.io/enforce=baseline
k label namespace ubs ubs-deps ubs.dev/gateway-access=true
k apply -f "$here/deploy-placement.yaml"
# Mutation must be live before any UBS or CNPG Pods are created.
placement=(k -n ubs run ubs-qa-placement-check --image "$VALKEY_IMAGE" --dry-run=server -o json)
for ((attempt = 0; attempt < 30; attempt++)); do
    if "${placement[@]}" | jq -e '.spec.nodeSelector["ubs.io.node-restriction.kubernetes.io/qa-control"] == "true"' >/dev/null; then
        break
    fi
    sleep 1
done
(( attempt < 30 )) || die 'trusted-node placement admission did not activate'

for key in VALKEY_PASSWORD WEBUI_SECRET WORKER_SECRET CI_SECRET ADMIN_PASSWORD ALICE_PASSWORD BOB_PASSWORD; do
    printf 'UBS_%s=%s\n' "$key" "$(openssl rand -hex 32)"
done >"$work/private/credentials.env"
# shellcheck source=/dev/null
source "$work/private/credentials.env"
printf '%s' "$UBS_CI_SECRET" >"$work/private/client-secret"
printf '%s' "$UBS_WORKER_SECRET" >"$state/worker-secret"
printf '%s' "$UBS_WEBUI_SECRET" >"$state/webui-secret"
printf '%s' "$UBS_VALKEY_PASSWORD" >"$state/valkey-password"
openssl req -new -x509 -nodes -newkey rsa:3072 -sha256 -days 3 \
    -subj '/CN=UBS disposable pod-worker QA CA' \
    -addext 'basicConstraints=critical,CA:true,pathlen:0' \
    -addext 'keyUsage=critical,keyCertSign,cRLSign' \
    -keyout "$state/ca.key" -out "$work/ca.crt"
openssl req -new -nodes -newkey rsa:2048 -sha256 -subj "/CN=*.$domain" \
    -keyout "$state/tls.key" -out "$state/tls.csr"
openssl x509 -req -sha256 -days 2 -in "$state/tls.csr" -CA "$work/ca.crt" -CAkey "$state/ca.key" \
    -set_serial "0x$(openssl rand -hex 16)" -out "$state/tls.crt" \
    -extfile <(printf 'subjectAltName=DNS:*.%s,DNS:%s\nextendedKeyUsage=serverAuth\n' "$domain" "$storage_host")
k -n kube-system create secret tls ubs-dev-tls --cert="$state/tls.crt" --key="$state/tls.key" \
    --dry-run=client -o yaml | secret_stream
k -n ubs create configmap ubs-dev-ca --from-file="ca.crt=$work/ca.crt"

printf '%s\n' 'Installing Gateway API, Traefik and the storage-only listener' >&2
download "$GATEWAY_API_MANIFEST_URL" "$GATEWAY_API_MANIFEST_SHA256" "$state/gateway-api.yaml"
k apply --server-side -f "$state/gateway-api.yaml"
gateway_crds=(crd/{gateways,httproutes,grpcroutes}.gateway.networking.k8s.io)
k wait --for=condition=Established "${gateway_crds[@]}" --timeout=120s
for crd in "${gateway_crds[@]}"; do
    bundle_version=$(k get "$crd" -o jsonpath='{.metadata.annotations.gateway\.networking\.k8s\.io/bundle-version}')
    [[ $bundle_version == "$GATEWAY_API_VERSION" ]] ||
        die "$crd has Gateway API bundle version '${bundle_version:-missing}'; expected $GATEWAY_API_VERSION"
done
download "$TRAEFIK_CHART_URL" "$TRAEFIK_CHART_SHA256" "$state/traefik.tgz"
h install rke2-traefik "$state/traefik.tgz" --namespace kube-system --skip-crds \
    -f "$kind/manifests/traefik-values.yaml" \
    --set-string "image.digest=${traefik_image#*@}" --set-string image.repository=library/traefik \
    --set-string deployment.kind=Deployment \
    --set-string 'nodeSelector.ubs\.io\.node-restriction\.kubernetes\.io/qa-control=true' \
    --set 'ports.websecure.hostPort=null,ports.ubs-grpc.hostPort=null' \
    --set ports.ubs-storage.port=10443,ports.ubs-storage.hostPort=443,ports.ubs-storage.expose.default=false \
    --set-string "ports.ubs-storage.hostIP=$STORAGE_IP" \
    --set-string "providers.kubernetesGateway.statusAddress.ip=$STORAGE_IP" \
    --set-string ports.ubs-storage.transport.respondingTimeouts.readTimeout=0 \
    --wait --timeout 5m
{
    render "$kind/manifests/gateway.yaml"
    cat <<YAML
    - name: ubs-storage
      hostname: "$storage_host"
      port: 10443
      protocol: HTTPS
      tls:
        mode: Terminate
        certificateRefs:
          - name: ubs-dev-tls
      allowedRoutes:
        kinds:
          - kind: HTTPRoute
        namespaces:
          from: Selector
          selector:
            matchLabels:
              kubernetes.io/metadata.name: ubs
YAML
} | k apply -f -
k -n kube-system wait --for=condition=Programmed gateway/ubs --timeout=120s
render "$here/deploy-storage-route.yaml" | k apply -f -

# K3s imports *.override inside the default server block and *.server at
# top level. Avoid editing the managed Corefile or adding a second hosts plugin.
render "$kind/manifests/coredns-rewrite.conf" >"$state/ubs-qa.override"
cat >"$state/ubs-storage.server" <<EOF
$storage_host:53 {
    hosts {
        $STORAGE_IP $storage_host
    }
}
EOF
k -n kube-system create configmap coredns-custom \
    --from-file="$state/ubs-qa.override" --from-file="$state/ubs-storage.server"
k -n kube-system rollout restart deployment/coredns
k -n kube-system rollout status deployment/coredns --timeout=120s

printf '%s\n' 'Installing PostgreSQL, Valkey and the QA identity provider' >&2
download "$CNPG_MANIFEST_URL" "$CNPG_MANIFEST_SHA256" "$state/cnpg.yaml"
sed -E -e "s#^([[:space:]]+(image|value):) ghcr.io/cloudnative-pg/cloudnative-pg:[^ ]+\$#\1 $CNPG_OPERATOR_IMAGE#" \
    -e 's/^([[:space:]]+imagePullPolicy:) Always$/\1 IfNotPresent/' \
    "$state/cnpg.yaml" | k apply --server-side -f -
k wait --for=condition=Established crd/clusters.postgresql.cnpg.io --timeout=120s
k -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=300s
render "$kind/manifests/postgres.yaml" | sed 's/storageClass: standard/storageClass: local-path/' | k apply -f -
k -n ubs-deps wait --for=condition=Ready cluster/ubs-pg --timeout=600s
copy_dependency_secret ubs-pg-app
copy_dependency_secret ubs-pg-ca
secret_file ubs-deps ubs-valkey --from-file="password=$state/valkey-password"
copy_dependency_secret ubs-valkey
secret_file ubs ubs-oidc --from-file="client-secret=$state/webui-secret"
secret_file ubs ubs-pod-worker-oidc --from-file="client-secret=$state/worker-secret"
openssl rand -base64 32 >"$state/api-session.keys"
openssl rand -base64 32 >"$state/signer.kek"
secret_file ubs ubs-api-session --from-file="keys=$state/api-session.keys"
secret_file ubs ubs-signer-kek --from-file="kek=$state/signer.kek"
openssl genpkey -algorithm Ed25519 -out "$state/dispatcher-private.pem"
openssl pkey -in "$state/dispatcher-private.pem" -pubout -out "$state/dispatcher-public.pem"
secret_file ubs ubs-dispatcher-private-key --from-file="private.pem=$state/dispatcher-private.pem"
secret_file ubs ubs-dispatcher-public-key --from-file="public.pem=$state/dispatcher-public.pem"
grep -v '^UBS_VALKEY_PASSWORD=' "$work/private/credentials.env" >"$state/keycloak.env"
secret_file ubs-deps ubs-keycloak --from-env-file="$state/keycloak.env"
render "$kind/keycloak/ubs-realm.json" >"$state/ubs-realm.json"
jq -e -f "$kind/keycloak/realm-contract.jq" "$state/ubs-realm.json" >/dev/null ||
    die 'Keycloak realm does not satisfy the QA identity contract'
realm_sha=$(sha256sum "$state/ubs-realm.json")
k -n ubs-deps create configmap ubs-keycloak-realm --from-file="$state/ubs-realm.json"
render "$kind/manifests/valkey.yaml" | k apply -f -
render "$kind/manifests/keycloak.yaml" | sed "s|@@REALM_SHA256@@|${realm_sha%% *}|g" | k apply -f -
render "$kind/manifests/keycloak-route.yaml" | k apply -f -
for name in ubs-valkey ubs-keycloak; do
    k -n ubs-deps rollout status "deployment/$name" --timeout=300s
done

printf '%s\n' 'Installing the UBS services and the Kubernetes-only build controller' >&2
k -n default get endpointslices -l kubernetes.io/service-name=kubernetes -o json |
    jq -e --arg release ubs -f "$kind/manifests/signer-kube-api-policy.jq" | k apply -f -
images=()
for binding in migrations:admin api:api webui:webui dispatcher:backend scheduler:backend \
    signer:backend srcstore:backend repostore:backend publisher:publisher podWorker:pod-worker; do
    component=${binding%:*}
    target=${binding#*:}
    images+=(--set-string "$component.image.tag=$tag"
        --set-string "$component.image.digest=${digests[$target]}")
done
render "$here/deploy-values.yaml" >"$state/ubs-values.yaml"
h install ubs "$repo/deploy/helm/ubs" --namespace ubs --timeout 10m --wait \
    -f "$kind/values-dev.yaml" -f "$kind/values-build.yaml" -f "$state/ubs-values.yaml" \
    "${provider[@]}" \
    --set-string "global.domain=$domain" --set-string "global.image.registry=$registry" \
    --set-string "api.config.oidc.issuer=$issuer" --set-string "dispatcher.config.oidc.issuer=$issuer" \
    --set-string "api.config.api.trusted_proxies[0]=$control_cidr" \
    --set-string "signer.globalKey.userId=UBS pod-worker QA <signer@$domain>" \
    --set-string "podWorker.config.gateway.url=https://worker.$domain:9443" \
    --set-string "podWorker.config.oidc.issuer=$issuer" \
    --set-string "podWorker.config.storage.trusted_origins[0]=https://$storage_host" \
    --set-string "podWorker.config.kubernetes.storage_hostname=$storage_host" \
    --set-string "podWorker.config.kubernetes.storage_ip=$STORAGE_IP" \
    "${images[@]}"
k -n ubs rollout status deployment/ubs-pod-worker --timeout=120s

{
    printf 'DOMAIN=%q\n' "$domain"
    printf 'API_URL=%q\n' "https://api.$domain:8443"
    printf 'BUILD_URL=%q\n' "https://build.$domain:8443"
    printf 'DOWNLOAD_URL=%q\n' "https://download.$domain:8443/repositories"
    printf 'ISSUER_URL=%q\n' "$issuer"
    printf 'CA_FILE=%q\n' "$work/ca.crt"
    printf 'BUILD_NAMESPACE=ubs-builds\nPOD_WORKER_DEPLOYMENT=ubs-pod-worker\n'
    printf 'POD_WORKER_POOL=qa-pod-worker\nDISK_OVERHEAD_MIB=512\nINPUT_BUDGET_MIB=1024\nOUTPUT_BUDGET_MIB=1024\n'
    printf 'BUILD_NODE=%s\n' "$BUILD_NODE"
    if [[ $mode == kata ]]; then
        printf 'KATA_RUNTIME_CLASS=%s\n' "$KATA_RUNTIME_CLASS"
    fi
} >"$work/deploy.env"
