#!/usr/bin/env bash
set -Eeuo pipefail
# Credentials and raw audit output stay out of both the report and the console.
set +avx
umask 077

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../../.." && pwd)
cd -- "$repo"
kind_dir=$repo/deploy/kind
kind_script=$kind_dir/ubs-kind.sh
state=$kind_dir/.state
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}
export KIND_EXPERIMENTAL_PROVIDER=$engine
domain=${UBS_DEV_DOMAIN:-ubs.localhost}
work=$repo/target/compat/mcp
report=${UBS_MCP_REPORT_DIR:-$work/report}
tag=smoke
image_targets=(admin backend api webui mcp publisher worker)
resource_path=/mcp
metadata=/.well-known/oauth-protected-resource/mcp

die() { printf 'mcp e2e: %s\n' "$*" >&2; exit 1; }
stage() { printf '\n==> %s\n' "$*"; }
k() { kubectl --context kind-ubs-dev "$@"; }
h() { helm --kube-context kind-ubs-dev "$@"; }
qa() { cargo run -p ubs-qa --locked -- --report-dir "$report" "$@"; }

usage() {
    printf 'Usage: %s {all|debian|routes|keycloak|diagnostics|compare|controls|request-lifecycle} [--skip-build]\n' "$0"
    printf 'Requires an unused ubs-dev cluster name and checkout Kind state.\n'
    printf 'On the host, map api/build/id/storage/download/worker.%s to 127.0.0.1.\n' "$domain"
    printf 'Install kind, kubectl and Helm as described in deploy/kind/README.md.\n'
    printf 'Options: UBS_DEV_DOMAIN, UBS_MCP_REPORT_DIR, UBS_MCP_OSC,\n'
    printf '         KIND_EXPERIMENTAL_PROVIDER. --skip-build reuses UBS images tagged smoke.\n'
    printf 'all/debian: UBS_MCP_NATIVE_ENV is a trusted env file for a separate disposable MCP/userns Pod deployment.\n'
    printf 'It exports UBS_MCP_{URL,API_URL,BFF_URL,ISSUER,DOWNLOAD_URL,CA,NATIVE_KUBECONFIG} and fixture admin/Alice passwords.\n'
    printf 'Use local HTTPS endpoints resolvable by curl and ubsc; Native config is read-only except fixture projects.\n'
}

case ${1:-} in
    all|debian|routes|keycloak|diagnostics|compare|controls|request-lifecycle)
        [[ $# == 1 || ( $# == 2 && $2 == --skip-build ) ]] || die 'only --skip-build is supported' ;;
    -h|--help) usage; exit ;;
    *) usage >&2; exit 2 ;;
esac

mode=$1
tools=(cargo curl jq kubectl openssl "$engine")
if [[ $mode != debian ]]; then tools+=(flock getent helm kind); fi
if [[ $mode == all || $mode == debian ]]; then
    [[ -n ${UBS_MCP_NATIVE_ENV:-} && -f $UBS_MCP_NATIVE_ENV ]] ||
        die 'set UBS_MCP_NATIVE_ENV to the env file for an authorized disposable native userns deployment'
    native_env=$(realpath -- "$UBS_MCP_NATIVE_ENV")
    tools+=(cpio gpg timeout xmllint xz)
fi
if [[ $mode == all ]]; then tools+=(rpmkeys); fi
if [[ $mode == diagnostics || $mode == controls ]]; then tools+=(cpio rpmkeys); fi
case $mode in
    all|diagnostics|controls)
        [[ ${UBS_E2E_KVM_BOOT_RPM:-} == /* && -s $UBS_E2E_KVM_BOOT_RPM &&
           ${UBS_E2E_KVM_BOOT_SHA256:-} =~ ^[a-f0-9]{64}$ ]] ||
            die 'native KVM builds require UBS_E2E_KVM_BOOT_RPM and UBS_E2E_KVM_BOOT_SHA256'
        expect_kvm=1
        ;;
    *) expect_kvm=0 ;;
esac
for tool in "${tools[@]}"; do
    command -v "$tool" >/dev/null || die "install $tool and add it to PATH"
done
if [[ $engine == podman ]]; then registry=localhost; else registry=; fi
mkdir -p -- "$work"
if [[ $mode != debian ]]; then
    for prefix in api build id storage download worker; do
        getent ahostsv4 "$prefix.$domain" | awk '$1 != "127.0.0.1" { exit 1 }' ||
            die "$prefix.$domain must resolve only to 127.0.0.1 on the host"
    done
    exec {lock}>"$work/cluster.lock"
    flock --nonblock "$lock" || die "another MCP run holds this checkout's cluster lock"
    clusters=$(kind get clusters)
    if [[ -e $state ]] || grep -Fxq ubs-dev <<<"$clusters"; then
        die 'refusing to reuse an existing ubs-dev cluster or Kind state'
    fi
fi
mkdir -p -- "$report"
report=$(cd -- "$report" && pwd)
[[ -z $(find "$report" -mindepth 1 -maxdepth 1 -print -quit) ]] ||
    die "report directory is not empty: $report"
if [[ $mode == all || $mode == debian || $mode == compare || $mode == controls ]]; then
    osc_target=${CARGO_TARGET_DIR:-target}
    export UBS_MCP_OSC=${UBS_MCP_OSC:-$osc_target/debug/ubsc}
    if [[ $UBS_MCP_OSC == "$osc_target/debug/ubsc" ]]; then
        cargo build -p ubs-cli --locked
    fi
    case $UBS_MCP_OSC in /*) ;; */*) UBS_MCP_OSC=$repo/$UBS_MCP_OSC ;; esac
    command -v "$UBS_MCP_OSC" >/dev/null || die 'ubs-cli is unavailable; set UBS_MCP_OSC'
fi
private=$(mktemp -d "$work/run.XXXXXXXX")

# Reuse the compatibility harness's ownership check and down/purge handling.
export UBS_E2E_WORK=$private
export KUBECONFIG=$state/kubeconfig
export UBS_MCP_URL=https://api.$domain:8443/mcp
export UBS_MCP_API_URL=https://api.$domain:8443
export UBS_MCP_BFF_URL=https://build.$domain:8443
export UBS_MCP_ISSUER=https://id.$domain:8443/realms/ubs
export UBS_MCP_DOWNLOAD_URL=https://download.$domain:8443/repositories
export UBS_MCP_CA=$state/ca.crt
export UBS_MCP_RESOLVE=127.0.0.1
export UBS_MCP_RPM_BASE=ubs-quickstart:base
export UBS_MCP_DEB_BASE=ubs-e2e:debianbase
export UBS_MCP_DEB_SOURCES=$private/debian
export UBS_MCP_ARTIFACT_DIR=$private/artifacts
UBS_MCP_PROJECT=ubs-mcp-$(openssl rand -hex 8)
export UBS_MCP_PROJECT
unset UBS_MCP_FAULT UBS_MCP_DIAG_STAGE
unset UBS_MCP_SYSRQ_DISPATCH
unset UBS_MCP_CANCELLATION_FIXTURE
unset UBS_MCP_WRITE_DEADLINE_KIND
mkdir -p "$report/logs" "$UBS_MCP_ARTIFACT_DIR"

cleanup() {
    local rc=$?
    trap - EXIT
    quarantine_report || rc=1
    if [[ -f $private/private/cluster-owner ]]; then
        bash "$here/env.sh" down || rc=1
    fi
    rm -rf -- "$private" || rc=1
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

edge_curl() {
    curl --disable --noproxy '*' --silent --show-error --max-time 10 \
        --cacert "$UBS_MCP_CA" "$@"
}

enroll_api_user() {
    local login=$1 token
    token=$(cat)
    [[ $token =~ ^[A-Za-z0-9._-]+$ ]] || die "missing fixture API token for $login"
    # The public API enrolls the approved identity on first authenticated use;
    # the private MCP listener intentionally only looks up existing subjects.
    printf 'header = "Authorization: Bearer %s"\n' "$token" |
        edge_curl --config - --fail --output /dev/null "$UBS_MCP_API_URL/person/$login"
}

edge_ready() {
    local mode=$1 deadline=$((SECONDS + 120)) path method expected actual ready
    while (( SECONDS < deadline )); do
        ready=true
        for path in "$resource_path" "$resource_path/readonly" "$metadata"; do
            method=POST
            expected=false
            case $path in
                "$resource_path") [[ $mode != both ]] || expected=true ;;
                "$resource_path/readonly") [[ $mode == disabled ]] || expected=true ;;
                "$metadata")
                    method=GET
                    [[ $mode == disabled ]] || expected=true ;;
            esac
            actual=false
            if [[ $method == GET ]]; then
                if edge_curl "$UBS_MCP_API_URL$path" | jq -e --arg resource "$UBS_MCP_URL" '.resource == $resource' >/dev/null 2>&1; then
                    actual=true
                fi
            elif edge_curl -X POST -D - -o /dev/null "$UBS_MCP_API_URL$path" |
                tr -d '\r' | grep -Fi "resource_metadata=\"$UBS_MCP_API_URL$metadata\"" >/dev/null; then
                actual=true
            fi
            if [[ $actual != "$expected" ]]; then
                ready=false
                break
            fi
        done
        [[ $ready != true ]] || return 0
        sleep 2
    done
    die "edge did not converge for $mode: $method $path routed to MCP=$actual, expected $expected"
}

scrub() {
    local secret
    local -a patterns=(
        -e 's/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/[REDACTED]/g'
        -e 's/(Bearer )[A-Za-z0-9._~+\/=-]+/\1[REDACTED]/gi'
        -e 's/("(access_token|refresh_token|id_token|client_secret)"[[:space:]]*:[[:space:]]*")[^"]*/\1[REDACTED]/gi'
        -e '/-----BEGIN [A-Z ]*PRIVATE KEY-----.*-----END [A-Z ]*PRIVATE KEY-----/c\[REDACTED]'
        -e '/-----BEGIN [A-Z ]*PRIVATE KEY-----/,/-----END [A-Z ]*PRIVATE KEY-----/c\[REDACTED]'
    )
    if [[ -f $state/credentials.env && $mode != debian ]]; then
        while IFS='=' read -r _ secret; do
            [[ $secret =~ ^[0-9a-f]+$ ]] && patterns+=(-e "s/$secret/[REDACTED]/g")
        done <"$state/credentials.env"
    fi
    if [[ ${native_lane:-0} == 1 ]]; then
        patterns+=(-e "s/$UBS_ADMIN_PASSWORD/[REDACTED]/g" -e "s/$UBS_ALICE_PASSWORD/[REDACTED]/g")
    fi
    sed -E "${patterns[@]}"
}

# A leak is a failed observation, not a successful redaction. Keep leaked
# lines out of published evidence, even when a product failure exposes one.
canary='synthetic-handoff-secret-marker-|ubs-mcp-canary-(token-|pem-not-a-key)|dWJzLW1jcC1jYW5hcnktcGVtLW5vdC1hLWtleQ==|THIS_IS_NOT_C'
leak='eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|Bearer [A-Za-z0-9._~+/=-]{20,}|-----BEGIN [A-Z ]*PRIVATE KEY-----'

check_logs() {
    local path=$1
    if grep -Eqi -- "$canary|$leak" "$path"; then
        printf 'mcp e2e: sensitive marker in evidence; offending evidence withheld\n' >&2
        return 1
    fi
}

quarantine_report() {
    local evidence rc=0
    while IFS= read -r -d '' evidence; do
        if ! check_logs "$evidence"; then
            # Do not upload structured evidence made invalid by redaction.
            mv -- "$evidence" "$private/quarantined-evidence"
            rc=1
        fi
    done < <(find "$report" -type f -print0)
    return "$rc"
}

capture() {
    local output=$1 rc=0
    shift
    "$@" >"$private/run.log" 2>&1 || rc=$?
    check_logs "$private/run.log" || rc=1
    scrub <"$private/run.log" | sed -E "/$canary/Id" >"$output" || return
    if (( rc != 0 )); then
        printf 'mcp e2e: command failed (%d); see %s\n' "$rc" "$output" >&2
    fi
    return "$rc"
}

collect() {
    local key=$1 component
    local out=$report/logs/$key raw=$private/$key-audit.jsonl
    mkdir -p -- "$out"
    h -n ubs get values ubs --all -o json |
        jq '{
            environment: .global.environment,
            routing: (.routing | {mode, layout, publicPort}),
            mcp: (.mcp | {enabled, endpoints, replicas})
        }' >"$out/helm.json" || return
    k -n ubs get pods -o json |
        jq '[.items[] | {pod: .metadata.name, containers: [.status.containerStatuses[]? | {name, image, imageID}]}]' \
        >"$out/images.json" || return
    : >"$raw"
    for component in api mcp; do
        k -n ubs logs -l "app.kubernetes.io/instance=ubs,app.kubernetes.io/component=$component" \
            --all-containers --tail=-1 --request-timeout=30s >>"$raw" || return
    done
    local rc=0
    check_logs "$raw" || rc=1
    scrub <"$raw" | sed -E "/$canary/Id" >"$out/audit.jsonl" || return
    return "$rc"
}

failed=0
run_phase() {
    local phase=$1 key=${2:-$1}
    local UBS_MCP_REPOSTORE_SHARDS UBS_MCP_METRICS_SOURCE
    if [[ $key == faults-baseline ]]; then
        UBS_MCP_REPOSTORE_SHARDS=$(h -n ubs get values ubs --all -o json |
            jq -er '.repostore.shards | length | select(. > 0)')
        export UBS_MCP_REPOSTORE_SHARDS
        UBS_MCP_METRICS_SOURCE=$(k -n ubs get deployment/ubs-api -o json |
            jq -er '.spec.template.spec.containers[] | select(.name == "api") |
                if ((.envFrom // []) | length) == 0 and
                    all(.env[]?; .name != "UBS_DIAGNOSTICS_METRICS_URL")
                then "unconfigured" else "not_observed" end')
        export UBS_MCP_METRICS_SOURCE
    fi
    phase_ok=true
    stage "Run $key contract"
    if ! capture "$report/logs/$key.log" qa mcp run --phase "$phase"; then
        failed=1
        phase_ok=false
    fi
    if ! collect "$key"; then failed=1; fi
    case $key in
        faults-baseline)
            if ! UBS_MCP_EGRESS_LOG="$report/logs/$key/audit.jsonl" \
                capture "$report/logs/$key-native-egress.log" qa mcp native-egress --phase "$key"; then
                failed=1
                phase_ok=false
            fi
            ;;
    esac
}

verify_egress() {
    local phase=$1
    if ! UBS_MCP_EGRESS_LOG="$report/logs/$phase/audit.jsonl" \
        capture "$report/logs/$phase-egress.log" qa mcp egress --phase "$phase"; then
        failed=1
    fi
}

deploy_phase() {
    local mode=$1
    shift
    stage "Deploy $mode"
    if ! "$kind_script" deploy "${values[@]}" "$@" --wait --timeout 5m; then
        # Helm keeps failed migration hooks until cleanup. Capture their
        # redacted logs now, before the owning cluster is removed.
        if k -n ubs get job/ubs-migrate >/dev/null 2>&1; then
            capture "$report/logs/deploy-$mode-migrate.log" \
                k -n ubs logs job/ubs-migrate --all-containers --tail=100 || true
        fi
        return 1
    fi
    k -n ubs rollout status deployment/ubs-api --timeout=180s
    if [[ $mode != disabled ]]; then
        k -n ubs rollout status deployment/ubs-mcp --timeout=180s
    fi
    edge_ready "$mode"
}

primary() {
    k -n ubs-deps get pod -l cnpg.io/cluster=ubs-pg,cnpg.io/instanceRole=primary -o json |
        jq -er '[.items[] | select(.metadata.deletionTimestamp == null)] |
            select(length == 1) | .[0].metadata.name'
}

pg() {
    local pod=$1
    shift
    k -n ubs-deps exec -i "$pod" -c postgres -- \
        psql --no-psqlrc -v ON_ERROR_STOP=1 -U postgres -d ubs "$@"
}

require_owned_kind() {
    local owner control node_ca config_ca
    owner=$(<"$private/private/cluster-owner")
    [[ $owner =~ ^[0-9a-f]{64}$ ]] || die 'missing owned Kind node'
    control=$("$engine" container inspect ubs-dev-control-plane |
        jq -er 'select(length == 1) | .[0] |
            select(.State.Running and .Config.Labels["io.x-k8s.kind.cluster"] == "ubs-dev") | .Id')
    [[ $control == "$owner" ]] || die 'expected the owned Kind control plane'
    node_ca=$("$engine" exec "$control" cat /etc/kubernetes/pki/ca.crt | sha256sum)
    config_ca=$(k config view --minify --flatten --raw -o json |
        jq -er '.clusters[0].cluster | select(.["insecure-skip-tls-verify"] != true) |
            .["certificate-authority-data"] | strings | select(length > 0)' |
        base64 --decode | sha256sum)
    [[ $node_ca == "$config_ca" ]] || die 'owned Kind kubeconfig CA mismatch'
}

principal_evidence() {
    local pg_primary subject id
    require_owned_kind
    subject=$(jq -er '[.users[] | select(.username == "admin") | .id] |
        select(length == 1) | .[0] | strings | select(length > 0)' "$kind_dir/keycloak/ubs-realm.json")
    pg_primary=$(primary)
    k -n ubs-deps wait --for=condition=Ready "pod/$pg_primary" --timeout=20s >/dev/null
    id=$(pg "$pg_primary" -qAtw -h /controller/run \
        -v "issuer=$UBS_MCP_ISSUER" -v "subject=$subject" <<'SQL'
BEGIN READ ONLY;
SET LOCAL statement_timeout = '5s';
SELECT u.id::text
FROM public.users AS u JOIN public.user_identities AS i ON i.user_id = u.id
WHERE u.login = 'admin' AND u.suspended_at IS NULL
  AND i.issuer = :'issuer' AND i.subject = :'subject';
COMMIT;
SQL
    )
    [[ $id =~ ^[1-9][0-9]{0,18}$ ]] || die 'expected exactly one fixture admin subject ID'
    jq -n --arg fixture "$UBS_MCP_PROJECT" --arg subject_id "$id" \
        '{fixture: $fixture, login: "admin", subject_id: $subject_id}' \
        >"$UBS_MCP_ARTIFACT_DIR/current-principal.json"
}

request_lifecycle() {
    require_owned_kind
    UBS_MCP_CANCELLATION_FIXTURE=$here/mcp-cancellation-fixture.sh \
        capture "$report/logs/cancel-stream.log" qa mcp cancel-stream || failed=1
    UBS_MCP_WRITE_DEADLINE_KIND=1 \
        capture "$report/logs/write-deadline.log" qa mcp write-deadline || failed=1
}

machine_identities() {
    local pg_primary client login subject
    pg_primary=$(primary)
    # The MCP audience cannot log in at the public API. Link the non-admin
    # fixture from the local realm before exercising the MCP edge.
    while read -r client login; do
        subject=$(jq -er --arg client "$client" '
            [.users[] | select(.serviceAccountClientId == $client) | .id] |
            select(length == 1) | .[0]
        ' "$kind_dir/keycloak/ubs-realm.json")
        pg "$pg_primary" -v "issuer=$UBS_MCP_ISSUER" -v "login=$login" -v "subject=$subject" <<'SQL'
WITH machine AS (INSERT INTO users (login) VALUES (:'login') RETURNING id)
INSERT INTO user_identities (issuer, subject, user_id)
SELECT :'issuer', :'subject', id FROM machine;
SQL
    done <<EOF
ubs-mcp-ci ubs-mcp-machine
EOF
}

trigger_key() {
    # Match the P2 fixture: use a disposable encryption key separate from the
    # session key ring. The API chart does not expose an extra Secret mount.
    openssl rand -base64 32 |
        k -n ubs create secret generic ubs-e2e-trigger-key --from-file=key=/dev/stdin
    k -n ubs patch deployment ubs-api --type strategic --patch \
        '{"spec":{"template":{"spec":{"containers":[{"name":"api","volumeMounts":[{"name":"e2e-trigger","mountPath":"/etc/ubs/secrets/e2e-trigger","readOnly":true}]}],"volumes":[{"name":"e2e-trigger","secret":{"secretName":"ubs-e2e-trigger-key","defaultMode":288}}]}}}}'
    values+=(--set-string api.config.trigger_tokens.active_kid=e2e
        --set-string 'api.config.trigger_tokens.keys[0].kid=e2e'
        --set-string 'api.config.trigger_tokens.keys[0].key_file=/etc/ubs/secrets/e2e-trigger/key')
}

fault() (
    local ns=$1 name=$2 key=$3 replicas selector
    failed=0
    replicas=$(k -n "$ns" get deployment "$name" -o jsonpath='{.spec.replicas}')
    [[ $replicas =~ ^[1-9][0-9]*$ ]] || die "$name was not running before fault injection"
    selector=$(k -n "$ns" get deployment "$name" -o json |
        jq -er '.spec.selector.matchLabels | to_entries | map("\(.key)=\(.value)") | join(",") | select(length > 0)')
    restore() {
        local rc=$?
        trap - EXIT
        k -n "$ns" scale deployment "$name" --replicas="$replicas" || rc=1
        k -n "$ns" rollout status "deployment/$name" --timeout=300s || rc=1
        exit "$rc"
    }
    trap restore EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    k -n "$ns" scale deployment "$name" --replicas=0
    local pods
    pods=$(k -n "$ns" get pods -l "$selector" -o name)
    if [[ -n $pods ]]; then
        k -n "$ns" wait --for=delete pods -l "$selector" --timeout=180s
    fi
    [[ -z $(k -n "$ns" get pods -l "$selector" -o name) ]] || die "$name still has live Pods"
    export UBS_MCP_FAULT=$key
    if [[ $key == valkey ]]; then export UBS_MCP_DIAG_STAGE=valkey-down; fi
    if [[ $key == keycloak ]]; then
        UBS_MCP_FAULT=keycloak-warm run_phase faults faults-keycloak-warm
        # The verifier belongs to the API process. Restart it with the IdP
        # still offline and wait for the new API Pods before probing cold JWKS.
        k -n ubs rollout restart deployment/ubs-api
        k -n ubs rollout status deployment/ubs-api --timeout=120s
        UBS_MCP_FAULT=keycloak-cold run_phase faults faults-keycloak-cold
    else
        run_phase faults "faults-$key"
    fi
    (( failed == 0 )) || : >"$private/fault-contract-failed"
)

keycloak_fault() {
    UBS_MCP_FAULT=keycloak-prepare run_phase faults faults-keycloak-prepare
    [[ $phase_ok == true ]] || die 'could not prove both endpoints before the IdP outage'
    fault ubs-deps ubs-keycloak keycloak
    if [[ -f $private/fault-contract-failed ]]; then failed=1; fi
    edge_curl --fail --retry 10 --retry-all-errors --retry-max-time 45 \
        "$UBS_MCP_ISSUER/.well-known/openid-configuration" |
        jq -e --arg issuer "$UBS_MCP_ISSUER" '.issuer == $issuer' >/dev/null
    UBS_MCP_FAULT=keycloak-recovered run_phase faults faults-keycloak-recovered
}

verify_artifacts() {
    local format=$1 name leap debian dir=$private/install
    local -a files
    mkdir -p "$dir"
    case $format in
        rpm) files=(hello.rpm pubkey.asc repomd.xml repomd.xml.asc repomd.xml.key) ;;
        deb) files=(ubs-support.deb deb-pubkey.asc deb-Release deb-Release.gpg deb-Packages) ;;
    esac
    for name in "${files[@]}"; do
        cp "$UBS_MCP_ARTIFACT_DIR/$name" "$dir/" || return
    done
    if [[ $format == rpm ]]; then
        leap=$(sed -n 's/^leap = "\(.*\)"$/\1/p' "$here/images.toml")
        "$engine" run --rm --network none -v "$dir:/input:ro" \
            -v "$here/container/verify-signature.sh:/verify.sh:ro" "$leap" sh -ec '
            sh /verify.sh rpm
            sh /verify.sh repomd
            rpm --import /input/pubkey.asc
            rpm -i /input/hello.rpm
            test "$(ubs-e2e-hello)" = "Hello from UBS 1.0"
        '
        return
    fi
    debian=$(sed -n 's/^debian = "\(.*\)"$/\1/p' "$here/images.toml")
    "$engine" run --rm -i -v "$dir:/input:ro" "$debian" sh -eu <<'VERIFY'
export LC_ALL=C DEBIAN_FRONTEND=noninteractive
apt-get -o APT::Update::Error-Mode=any update -qq
apt-get install -y -qq --no-install-recommends gpg gpgv
gpg --batch --dearmor -o /tmp/ubs-keyring.gpg /input/deb-pubkey.asc
gpgv --keyring /tmp/ubs-keyring.gpg /input/deb-Release.gpg /input/deb-Release

index_hash=$(sha256sum /input/deb-Packages)
size=$(wc -c </input/deb-Packages)
awk -v hash="${index_hash%% *}" -v size="$size" '
    /^[^[:space:]]/ { sha256 = ($0 == "SHA256:") }
    sha256 && $1 == hash && $2 == size && ($3 == "Packages" || $3 == "./Packages") { n++ }
    END { exit(n != 1) }
' /input/deb-Release

package_hash=$(sha256sum /input/ubs-support.deb)
size=$(wc -c </input/ubs-support.deb)
awk -v hash="${package_hash%% *}" -v size="$size" '
    BEGIN { RS=""; FS="\n" }
    {
        package = digest = bytes = 0
        for (i = 1; i <= NF; i++) {
            if ($i == "Package: ubs-support") package = 1
            if ($i == "SHA256: " hash) digest = 1
            if ($i == "Size: " size) bytes = 1
        }
        if (package && digest && bytes) n++
    }
    END { exit(n != 1) }
' /input/deb-Packages

dpkg -i /input/ubs-support.deb
test "$(cat /usr/share/ubs-support/message.txt)" = "support=1"
VERIFY
}

rust_osc_build() (
    # Subshell-scoped variables remain available to the EXIT cleanup on return.
    format=$1
    dir=$private/osc-rust-$format
    project=$UBS_MCP_PROJECT:rust-$format
    case $format in
        rpm)
            base=$UBS_MCP_RPM_BASE
            package=ubs-e2e-hello
            conf=$dir/prjconf
            source=$here/fixtures/hello
            files=(ubs-e2e-hello.spec hello.sh)
            ;;
        deb)
            base=$UBS_MCP_DEB_BASE
            package=ubs-support
            conf=$here/fixtures/debian/prjconf
            source=$UBS_MCP_DEB_SOURCES/sources/$package
            files=(ubs-support_1.0.dsc ubs-support_1.0.tar.xz)
            ;;
    esac
    mkdir -p "$dir" || return
    cd "$dir" || return
    unset OSC_ACCESS_TOKEN OSC_OIDC_CLIENT_SECRET
    printf '[general]\napiurl = %s\nuse_keyring = 0\n[%s]\ncafile = %s\n' \
        "$UBS_MCP_API_URL" "$UBS_MCP_API_URL" "$UBS_MCP_CA" >"$dir/oscrc" || return

    osc_login() {
        osc_token=$(fixture_admin_login)
    }
    osc_command() {
        local operation=$1 rc=0
        shift
        OSC_ACCESS_TOKEN="$osc_token" timeout 45s "$UBS_MCP_OSC" --config "$dir/oscrc" "$@" || rc=$?
        if (( rc != 0 )); then
            printf 'ubsc %s: %s failed (exit %d)\n' "$format" "$operation" "$rc" >&2
        fi
        return "$rc"
    }
    project_status() {
        printf 'header = "Authorization: Bearer %s"\n' "$osc_token" |
            edge_curl --config - -o /dev/null -w '%{http_code}' "$UBS_MCP_API_URL/source/$project/_meta"
    }
    cleanup_project() {
        local rc=$? status
        trap - EXIT
        if osc_login; then
            # Check absence even after a failed create: the PUT may have committed.
            if ! status=$(project_status) || [[ $status != 404 ]]; then
                osc_command delete-project api -X DELETE "/source/$project?force=1" >/dev/null || rc=1
                status=$(project_status) || status=
            fi
            if [[ $status == 404 ]]; then
                printf 'ubsc %s: cleanup confirmed (project metadata HTTP 404)\n' "$format"
            else
                printf 'ubsc %s: cleanup could not confirm project removal\n' "$format" >&2
                rc=1
            fi
        else
            printf 'ubsc %s: cleanup could not obtain a fresh token\n' "$format" >&2
            rc=1
        fi
        exit "$rc"
    }

    printf '<project name="%s"><title>MCP ubsc comparison</title><description/><repository name="standard"><path project="%s" repository="standard"/><arch>x86_64</arch></repository></project>\n' \
        "$project" "$base" >"$dir/project.xml" || return
    printf '<package name="%s" project="%s"><title>MCP ubsc comparison</title><description/></package>\n' \
        "$package" "$project" >"$dir/package.xml" || return
    if [[ $format == rpm ]]; then
        printf '%s\n' '# MCP fixture uses the inherited RPM base configuration.' >"$conf" || return
    fi
    osc_login || return
    trap cleanup_project EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    osc_command create-project meta prj "$project" -F "$dir/project.xml" >/dev/null || return
    osc_command set-project-config meta prjconf "$project" -F "$conf" >/dev/null || return
    case $format in
        rpm) qa mcp fixture-policy "$project" || return ;;
        deb) qa mcp fixture-policy "$project" --debian || return ;;
    esac
    osc_command create-package meta pkg "$project" "$package" -F "$dir/package.xml" >/dev/null || return
    osc_command checkout co "$project" "$package" >/dev/null || return
    cd "$dir/$project/$package" || return
    for file in "${files[@]}"; do cp -- "$source/$file" . || return; done
    osc_command add-sources add "${files[@]}" >/dev/null || return
    osc_command commit ci -m 'Submit the MCP lifecycle comparison fixture' >/dev/null || return
    printf 'ubsc %s: source commit succeeded\n' "$format"
    cd "$dir" || return

    code=
    deadline=$((SECONDS + 1200))
    refresh=$SECONDS
    while (( SECONDS < deadline )); do
        if (( SECONDS >= refresh )); then
            osc_login || return
            refresh=$((SECONDS + 120))
        fi
        osc_command poll-build api "/build/$project/_result?repository=standard&arch=x86_64&package=$package" \
            >"$dir/result.xml" || return
        code=$(xmllint --xpath "string(/resultlist/result/status[@package='$package']/@code)" "$dir/result.xml") || return
        case $code in
            succeeded|unchanged) break ;;
            failed|broken|excluded|disabled)
                printf 'ubsc %s: build ended with %s\n' "$format" "$code" >&2
                return 1
                ;;
        esac
        sleep 5
    done
    case $code in
        succeeded|unchanged) ;;
        *) printf 'ubsc %s: build did not finish before the deadline\n' "$format" >&2; return 1 ;;
    esac
    osc_command list-build-binaries api "/build/$project/standard/x86_64/$package" >"$dir/binaries.xml" || return
    xmllint --xpath '/binarylist/binary/@filename' "$dir/binaries.xml" |
        grep -o 'filename="[^"]*"' | sed -e 's/^filename="//' -e 's/"$//' |
        LC_ALL=C sort -u >"$dir/binaries.txt" || return
    if [[ ! -s $UBS_MCP_ARTIFACT_DIR/$format-binaries.txt ]]; then
        printf 'ubsc %s: build succeeded, but MCP produced no binary list to compare\n' "$format" >&2
        return 1
    fi
    LC_ALL=C sort -u "$UBS_MCP_ARTIFACT_DIR/$format-binaries.txt" >"$dir/mcp-binaries.txt" || return
    diff -u "$dir/mcp-binaries.txt" "$dir/binaries.txt" || return
    printf 'ubsc %s: build output matches MCP:\n' "$format"
    cat "$dir/binaries.txt"
)

fixture_admin_login() {
    if [[ ${native_lane:-0} == 1 ]]; then
        qa mcp fixture-admin-token
    else
        bash "$here/env.sh" admin-login "$UBS_MCP_API_URL"
    fi
}

debian_lane() (
    local native_lane=1 key leak=$leak
    unset UBS_MCP_URL UBS_MCP_API_URL UBS_MCP_BFF_URL UBS_MCP_ISSUER UBS_MCP_DOWNLOAD_URL \
        UBS_MCP_CA UBS_MCP_RESOLVE UBS_MCP_NATIVE_KUBECONFIG UBS_MCP_NATIVE_WORKER_ID \
        UBS_ADMIN_PASSWORD UBS_ALICE_PASSWORD
    # Explicit opt-in to an operator-provided, disposable QA environment.
    # shellcheck source=/dev/null
    source "$native_env" || exit
    for key in UBS_MCP_URL UBS_MCP_API_URL UBS_MCP_BFF_URL UBS_MCP_ISSUER UBS_MCP_DOWNLOAD_URL; do
        [[ ${!key:-} == https://* && ${!key} != *".$domain:8443"* ]] ||
            die "$key must be the separate disposable HTTPS endpoint"
    done
    [[ -s ${UBS_MCP_CA:-} && -s ${UBS_MCP_NATIVE_KUBECONFIG:-} &&
       ${UBS_ADMIN_PASSWORD:-} =~ ^[a-f0-9]{32,}$ && ${UBS_ALICE_PASSWORD:-} =~ ^[a-f0-9]{32,}$ ]] ||
        die 'native MCP lane requires the disposable CA, kubeconfig and fixture credentials'
    leak+="|$UBS_ADMIN_PASSWORD|$UBS_ALICE_PASSWORD"
    # Check directly written Rust evidence while lane credentials are in scope.
    trap 'rc=$?; trap - EXIT; quarantine_report || rc=1; exit "$rc"' EXIT
    local -a native=(kubectl --kubeconfig "$UBS_MCP_NATIVE_KUBECONFIG" -n ubs)
    UBS_MCP_NATIVE_WORKER_ID=$(
        "${native[@]}" get cm ubs-pod-worker -o json |
            jq -er '[.data[]
                | select(test("(?m)^  pool: \"?qa-pod-worker\"?$"))
                | select(test("(?m)^  kind: \"?kubernetes\"?$"))
                | select(test("(?m)^    runtime_class:") | not)
                | capture("(?m)^worker:\\n(?:  [^\\n]*\\n)*?  id: \"?(?<id>[a-zA-Z0-9][a-zA-Z0-9._:-]{0,127})\"?$")
                | .id] | select(length == 1) | .[0]'
    ) || die 'cannot identify a native userns controller in qa-pod-worker'
    export UBS_MCP_NATIVE_WORKER_ID
    jq -n --arg worker "$UBS_MCP_NATIVE_WORKER_ID" \
        '{worker: $worker, mode: "userns", pool: "qa-pod-worker"}' \
        >"$report/native-debian-userns.json" || exit
    "${native[@]}" rollout status deployment/ubs-pod-worker --timeout=120s || exit
    qa e2e prepare-debian-base --cache "$work/cache" || exit
    fixture_admin_login |
        qa e2e seed-debian-base --api "$UBS_MCP_API_URL" --ca "$UBS_MCP_CA" \
            --cache "$work/cache" --admin-token-stdin || exit
    bash "$here/fixtures/debian/recipes/prepare.sh" "$UBS_MCP_DEB_SOURCES" || exit
    capture "$report/logs/debian.log" qa mcp run --phase debian || exit
    capture "$report/logs/native-install-deb.log" verify_artifacts deb || exit
    capture "$report/logs/osc-rust-deb.log" rust_osc_build deb
)

if [[ $mode == debian ]]; then
    debian_lane
    printf 'MCP native Debian evidence: %s\n' "$report"
    exit
fi

stage 'Start an owned Kind cluster'
UBS_E2E_EXPECT_KVM=$expect_kvm bash "$here/env.sh" up
# shellcheck source=/dev/null
source "$state/credentials.env"
export UBS_ADMIN_PASSWORD UBS_ALICE_PASSWORD UBS_BOB_PASSWORD
export UBS_MCP_CI_SECRET UBS_CI_SECRET UBS_WEBUI_SECRET
while IFS='=' read -r _ secret; do
    [[ $secret =~ ^[0-9a-f]+$ ]] && leak+="|$secret"
done <"$state/credentials.env"

case $mode in
    routes|keycloak|compare|request-lifecycle) image_targets=(admin backend api webui mcp publisher) ;;
esac
if [[ $# == 1 ]]; then
    stage 'Build local images'
    "$kind_script" build-images "$tag" "${image_targets[@]}"
fi
images=()
for target in "${image_targets[@]}"; do images+=("${registry:+$registry/}ubs-$target:$tag"); done
"$kind_script" load-image "${images[@]}"
values=(
    -f "$kind_dir/values-storage.yaml" -f "$kind_dir/values-build.yaml"
    -f "$kind_dir/values-mcp.yaml" -f "$here/values-mcp-e2e.yaml"
    --set-string "global.image.registry=$registry"
    --set-string "srcstore.shards[0].externalOrigin=https://storage.$domain:8443"
    --set-string "repostore.shards[0].externalOrigin=https://storage.$domain:8443"
)
for component in migrations api webui mcp dispatcher scheduler signer publisher srcstore repostore; do
    values+=(--set-string "$component.image.tag=$tag" --set-string "$component.image.pullPolicy=Never")
done
deploy_phase both
git rev-parse HEAD >"$report/commit.txt"
if [[ $mode == keycloak ]]; then
    bash "$here/env.sh" admin-login "$UBS_MCP_API_URL" | enroll_api_user admin
    keycloak_fault
    printf 'MCP Keycloak fault evidence: %s\n' "$report"
    exit "$failed"
fi
if [[ $mode == request-lifecycle ]]; then
    bash "$here/env.sh" admin-login "$UBS_MCP_API_URL" | enroll_api_user admin
    request_lifecycle
    printf 'MCP request lifecycle evidence: %s\n' "$report"
    exit "$failed"
fi
bash "$here/env.sh" writer-login "$UBS_MCP_API_URL" | enroll_api_user alice
if [[ $mode == routes ]]; then
    bash "$here/env.sh" admin-login "$UBS_MCP_API_URL" | enroll_api_user admin
    capture "$report/logs/gateway-host.log" qa mcp gateway-host || failed=1
    run_phase routes
    deploy_phase readonly --set mcp.endpoints=readonly
    run_phase routes-readonly
    deploy_phase disabled --set mcp.enabled=false
    run_phase disabled
    printf 'MCP route evidence: %s\n' "$report"
    exit "$failed"
fi
trigger_key
deploy_phase both
if [[ $mode == compare ]]; then
    bash "$here/env.sh" admin-login "$UBS_MCP_API_URL" | enroll_api_user admin
    principal_evidence
    capture "$report/logs/compare-both.log" qa mcp compare || failed=1
    collect both || failed=1
    verify_egress both
    deploy_phase readonly --set mcp.endpoints=readonly
    capture "$report/logs/compare-readonly.log" qa mcp compare --readonly || failed=1
    collect readonly || failed=1
    verify_egress readonly
    printf 'MCP business comparison evidence: %s\n' "$report"
    exit "$failed"
fi
machine_identities
bash "$here/env.sh" reader-login "$UBS_MCP_API_URL" | enroll_api_user bob
printf '%s' "$UBS_CI_SECRET" |
    edge_curl --fail --data grant_type=client_credentials --data client_id=ubs-ci \
        --data-urlencode 'client_secret@-' "$UBS_MCP_ISSUER/protocol/openid-connect/token" |
    jq -er '.access_token | strings' | enroll_api_user ubs-e2e
"$kind_script" deploy-worker --set-string "global.image.registry=$registry" \
    --set-string "worker.image.tag=$tag" --set-string worker.image.pullPolicy=Never \
    --set-string worker.config.worker.pool=qa-kvm
k -n ubs-workers rollout status daemonset/ubs-worker --timeout=300s

stage 'Seed the locked build roots'
cache=$work/cache
qa e2e base-archive --cache "$cache/rpms" --out "$private/base.cpio"
bash "$here/env.sh" admin-login "$UBS_MCP_API_URL" |
    qa e2e seed-base --api "$UBS_MCP_API_URL" --download-url "$UBS_MCP_DOWNLOAD_URL" \
        --ca "$UBS_MCP_CA" --archive "$private/base.cpio" --project "$UBS_MCP_RPM_BASE" --admin-token-stdin
if [[ $mode == controls || $mode == all ]]; then
    principal_evidence
    h -n ubs-workers get values ubs --all -o json |
        jq -e '.worker.config.build.vm_type == "kvm" and .worker.config.worker.pool == "qa-kvm"' >/dev/null ||
        die 'SysRq dispatch checks require the owned native KVM worker pool'
    export UBS_MCP_SYSRQ_DISPATCH=1
    request_lifecycle
fi
if [[ $mode == diagnostics ]]; then
    UBS_MCP_FAULT=prepare UBS_MCP_DIAG_STAGE=prepare run_phase faults faults-prepare
    UBS_MCP_FAULT=baseline UBS_MCP_DIAG_STAGE=normal run_phase faults faults-baseline
    UBS_MCP_FAULT=cleanup UBS_MCP_DIAG_STAGE=cleanup run_phase faults faults-cleanup
    printf 'MCP diagnostic evidence: %s\n' "$report"
    exit "$failed"
fi
if [[ $mode == controls ]]; then
    capture "$report/logs/gateway-host.log" qa mcp gateway-host || failed=1
    capture "$report/logs/compare-both.log" qa mcp compare || failed=1
    collect both || failed=1
    verify_egress both
    deploy_phase readonly --set mcp.endpoints=readonly
    capture "$report/logs/compare-readonly.log" qa mcp compare --readonly || failed=1
    collect readonly || failed=1
    verify_egress readonly
    printf 'MCP build control and Gateway Host evidence: %s\n' "$report"
    exit "$failed"
fi
run_phase both
verify_egress both
rpm_install=false
rpm_build=failed
deb_build=failed
if capture "$report/logs/native-install.log" verify_artifacts rpm; then
    rpm_install=true
else
    failed=1
fi
if capture "$report/logs/osc-rust-rpm.log" rust_osc_build rpm; then rpm_build=passed; else failed=1; fi
if debian_lane; then deb_build=passed; else failed=1; fi
if [[ $rpm_install == true && $deb_build == passed ]]; then
    printf 'true\n' >"$report/native-install.json"
else
    printf 'false\n' >"$report/native-install.json"
fi
printf '{"rpm":"%s","deb":"%s"}\n' "$rpm_build" "$deb_build" >"$report/rust-osc-build.json"

deploy_phase readonly --set mcp.endpoints=readonly
run_phase readonly
verify_egress readonly

deploy_phase both
UBS_MCP_FAULT=prepare UBS_MCP_DIAG_STAGE=prepare run_phase faults faults-prepare
UBS_MCP_FAULT=baseline UBS_MCP_DIAG_STAGE=normal run_phase faults faults-baseline
for key in valkey keycloak api; do
    # Distinguish a contract failure (continue to the next case) from a failed
    # injection/recovery (do not continue testing a misconfigured cluster).
    case $key in
        keycloak) keycloak_fault; continue ;;
        api) fault_ns=ubs; target=ubs-api ;;
        *) fault_ns=ubs-deps; target=ubs-$key ;;
    esac
    fault "$fault_ns" "$target" "$key"
    if [[ -f $private/fault-contract-failed ]]; then failed=1; fi
    k -n "$fault_ns" rollout status "deployment/$target" --timeout=300s
    k -n "$fault_ns" get deployment "$target" -o json |
        jq -e '.spec.replicas > 0 and .status.readyReplicas == .spec.replicas' >/dev/null
done
UBS_MCP_FAULT=cleanup UBS_MCP_DIAG_STAGE=cleanup run_phase faults faults-cleanup

run_phase routes
deploy_phase disabled --set mcp.enabled=false
run_phase disabled

if ! capture "$report/logs/summarize.log" qa mcp summarize; then failed=1; fi
printf 'MCP evidence: %s\n' "$report"
exit "$failed"
