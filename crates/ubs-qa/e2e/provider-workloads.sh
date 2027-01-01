# shellcheck shell=bash
# shellcheck disable=SC2154 # repo_root and evidence are assigned by provider.sh.
# Sourced by provider.sh. Live cases only; evidence is not an input.

provider_workloads_die() { printf 'provider workloads: %s\n' "$*" >&2; exit 1; }

provider_packages() (
    local out=$evidence/packages kind step
    command -v jq >/dev/null || provider_workloads_die 'jq is required'
    UBS_QA_POD_REPORT=$out UBS_QA_PROVIDER_PACKAGE_PUBLICATION=1 \
        bash "$repo_root/crates/ubs-qa/e2e/pod-worker.sh" userns --scenario sizing
    jq -e '.status == "passed" and .mode == "userns"' "$out/run.json" >/dev/null
    for kind in rpm debian; do
        for step in build install; do
            jq -e --arg id "pod.$kind.$step" 'any(.steps[]; .id == $id and .status == "pass")' \
                "$out/report.json" >/dev/null
            [[ -s $out/pod.$kind.$step.json ]] || provider_workloads_die "missing $kind $step evidence"
        done
    done
    [[ -s $out/sizing/rpm-publication.json && -s $out/sizing/debian-publication-Packages ]] ||
        provider_workloads_die 'missing validated RPM or Debian repository publication'
)

provider_private_header() {
    local file=$1 name=$2 mode
    [[ $file == /* && $file != "$evidence"/* && -f $file && ! -L $file && -O $file ]] ||
        provider_workloads_die "$name must be a private, owner-owned file outside evidence (absolute path)"
    mode=$(stat -c '%a' -- "$file")
    (( (8#$mode & 077) == 0 )) || provider_workloads_die "$name must not be group or world accessible"
    # Validate in awk without sending the credential to argv, stdout or stderr.
    awk -v prefix="$name: " 'NR == 1 && index($0,prefix) == 1 && length($0) > length(prefix) {ok=1}
        END {exit !(NR == 1 && ok)}' "$file" || provider_workloads_die "expected one $name header"
}

provider_yocto_prereqs() {
    local tool
    [[ $- != *x* ]] || provider_workloads_die 'disable shell tracing before using credentials'
    [[ ${UBS_QA_PROVIDER_DISPOSABLE:-} == 1 ]] ||
        provider_workloads_die 'authorize the dedicated lab with UBS_QA_PROVIDER_DISPOSABLE=1'
    : "${UBS_QA_PROVIDER_API:?set the dedicated lab HTTPS API origin}"
    : "${UBS_QA_PROVIDER_KUBECONFIG:?set the private lab kubeconfig}"
    : "${UBS_QA_PROVIDER_NAMESPACE:?set the dedicated Yocto build namespace}"
    : "${UBS_QA_PROVIDER_OWNER:?set the dedicated Yocto controller owner label}"
    : "${UBS_QA_PROVIDER_WRITE_HEADER:?set the private Authorization header file}"
    : "${UBS_QA_PROVIDER_UI_HEADER:?set the private browser Cookie header file}"
    : "${UBS_QA_PROVIDER_LAB_PROBE:?set the reviewed read-only lab probe executable}"
    : "${UBS_QA_PROVIDER_CACHE_DOMAIN:?set the isolated root cache domain ID}"
    : "${UBS_QA_PROVIDER_YOCTO_PROJECT:?set the ordinary Scarthgap project}"
    : "${UBS_QA_PROVIDER_YOCTO_UNIT:?set the ordinary Scarthgap target unit}"
    : "${UBS_QA_PROVIDER_ARTIFACT:?set the expected deterministic Yocto publication filename}"
    for tool in kubectl curl jq python3 protoc gzip base64 sha256sum timeout cargo; do
        command -v "$tool" >/dev/null || provider_workloads_die "missing required tool: $tool"
    done
    [[ $UBS_QA_PROVIDER_API =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?$ ]] ||
        provider_workloads_die 'API must be an HTTPS origin without credentials or a path'
    [[ $UBS_QA_PROVIDER_NAMESPACE =~ ^[a-z0-9][a-z0-9-]*$ &&
        $UBS_QA_PROVIDER_OWNER =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]*$ ]] ||
        provider_workloads_die 'invalid namespace or owner label'
    [[ $UBS_QA_PROVIDER_KUBECONFIG == /* && -s $UBS_QA_PROVIDER_KUBECONFIG ]] ||
        provider_workloads_die 'provide an existing absolute lab kubeconfig'
    [[ $UBS_QA_PROVIDER_LAB_PROBE == /* && -x $UBS_QA_PROVIDER_LAB_PROBE ]] ||
        provider_workloads_die 'provide an executable absolute lab probe path'
    [[ $UBS_QA_PROVIDER_CACHE_DOMAIN =~ ^[1-9][0-9]{0,14}$ &&
        $UBS_QA_PROVIDER_ARTIFACT =~ ^[a-zA-Z0-9][a-zA-Z0-9._+-]*$ ]] ||
        provider_workloads_die 'invalid cache domain ID or artifact name'
    run_timeout=${UBS_QA_PROVIDER_TIMEOUT:-1800}
    [[ $run_timeout =~ ^[1-9][0-9]{0,4}$ ]] || provider_workloads_die 'invalid timeout in seconds'
    provider_private_header "$UBS_QA_PROVIDER_WRITE_HEADER" Authorization
    provider_private_header "$UBS_QA_PROVIDER_UI_HEADER" Cookie
    curl_ca=()
    if [[ -n ${UBS_QA_PROVIDER_CA:-} ]]; then
        [[ -r $UBS_QA_PROVIDER_CA ]] || provider_workloads_die 'unreadable API CA'
        curl_ca=(--cacert "$UBS_QA_PROVIDER_CA")
    fi
    download_root=$(provider_obs GET /configuration | python3 -c '
import sys
from urllib.parse import urlsplit
from xml.etree import ElementTree as ET

url = (ET.parse(sys.stdin).getroot().findtext(".//download_url") or "").strip().rstrip("/")
parsed = urlsplit(url)
assert parsed.scheme == "https" and parsed.hostname and not (
    parsed.username or parsed.password or parsed.query or parsed.fragment
), "publisher must advertise a credential-free HTTPS download URL"
print(url)')
    owner_selector="app.kubernetes.io/name=ubs-build,ubs.build/owner=$UBS_QA_PROVIDER_OWNER"
    proto_root=$repo_root/crates/ubs-proto/proto
}

provider_target() {
    project=$1 unit=$2
    repository=${UBS_QA_PROVIDER_REPOSITORY:-standard}
    arch=${UBS_QA_PROVIDER_ARCH:-x86_64}
    local value
    for value in "$project" "$unit" "$repository" "$arch"; do
        [[ $value =~ ^[a-zA-Z0-9][a-zA-Z0-9:_.-]*$ ]] || provider_workloads_die 'invalid fixture target'
    done
    unit_path="/build/$project/$repository/$arch/$unit"
    wave_path="/ui-api/v1/projects/$project/yocto/builds/$repository/$arch"
    result_path="/build/$project/_result?repository=$repository&arch=$arch&package=$unit&multibuild=1"
    command_path="/build/$project?package=$unit&repository=$repository&arch=$arch"
}

provider_http() {
    local header=$1 method=$2 path=$3
    shift 3
    curl --disable --proto '=https' --silent --show-error --fail --max-time 45 \
        "${curl_ca[@]}" --header "@$header" --request "$method" "$@" "$UBS_QA_PROVIDER_API$path"
}

provider_obs() { provider_http "$UBS_QA_PROVIDER_WRITE_HEADER" "$@"; }
provider_wave() { provider_http "$UBS_QA_PROVIDER_UI_HEADER" GET "$wave_path"; }

provider_kube() {
    kubectl --kubeconfig "$UBS_QA_PROVIDER_KUBECONFIG" --namespace "$UBS_QA_PROVIDER_NAMESPACE" "$@"
}

provider_kget() { provider_kube --request-timeout=15s get "$@"; }

provider_exit() {
    local status=$1
    if [[ -n $log_pid ]]; then
        kill "$log_pid" 2>/dev/null || :
        wait "$log_pid" 2>/dev/null || :
    fi
    if (( status != 0 )) && [[ -n $pending_command ]]; then
        if ! provider_obs POST "$pending_command&cmd=abortbuild" >/dev/null; then
            printf 'Scoped abort failed; drain and reconcile the dedicated pool before reuse.\n' >&2
        fi
        printf 'Acceptance did not complete; follow the lab cleanup procedure.\n' >&2
    fi
}

provider_history() {
    python3 - "$1" "$2" <<'PY'
import sys
from xml.etree import ElementTree as ET

root = ET.parse(sys.argv[1]).getroot()
assert root.tag == 'buildhistory', root.tag
entries = root.findall('entry')
if sys.argv[2] == 'time':
    assert entries, 'expected a public success history entry'
    print(int(entries[-1].attrib['time']))
else:
    print(len(entries))
PY
}

provider_start() {
    local out=$1 deadline=$((SECONDS + run_timeout)) selected pods observed job_selector
    mkdir -p -- "$out"
    provider_wave > "$out/wave-before.json"
    jq -e '.plan_id > 0 and all(.jobs[]; .state == "done" or .state == "cancelled" or .state == "failed")' \
        "$out/wave-before.json" >/dev/null || provider_workloads_die 'installed plan must be idle before rebuild'
    provider_obs GET "$unit_path/_history" > "$out/history-before.xml"
    provider_kget jobs,pods -l "$owner_selector" -o json | jq -e '.items == []' >/dev/null ||
        provider_workloads_die 'the dedicated controller must be idle with no other workload'
    pending_command=$command_path
    provider_obs POST "$command_path&cmd=rebuild" > "$out/rebuild.xml"
    while :; do
        selected=$(provider_kget jobs -l "$owner_selector" -o json | jq -ec '
            if (.items | length) > 1 then error("more than one Job in the dedicated pool")
            else .items[0] // null end')
        if [[ $selected != null ]]; then
            job=$(jq -er '.metadata.name' <<< "$selected")
            job_uid=$(jq -er '.metadata.uid' <<< "$selected")
            [[ $job =~ ^ubsb-([0-9a-f]{1,13})-([0-9a-f]{1,8})$ ]] || provider_workloads_die 'unexpected Job name'
            job_id=$((16#${BASH_REMATCH[1]})) attempt=$((16#${BASH_REMATCH[2]}))
            (( job_id > 0 && attempt > 0 )) || provider_workloads_die 'invalid job identity'
            job_selector="$owner_selector,batch.kubernetes.io/controller-uid=$job_uid"
            pods=$(provider_kget pods -l "$job_selector" -o json | jq -ec '
                if (.items | length) > 1 then error("more than one Pod for the Job")
                else .items[0] // null end')
            if jq -e 'any(.status.initContainerStatuses[]?; .name == "build" and .state.running != null)' \
                <<< "$pods" >/dev/null; then
                break
            fi
        fi
        (( SECONDS < deadline )) || provider_workloads_die "timed out waiting for $project/$unit to enter build"
        sleep 1
    done
    # Keep actual admitted data but omit commands, environment, ConfigMap payload and tickets.
    jq -s '
        def spec: {
            init: [.initContainers[] | {name,image,resources,volumeMounts}],
            regular: [.containers[] | {name,image,resources,volumeMounts}],
            volumes: [.volumes[] | {name,emptyDir}], hostUsers,runtimeClassName,restartPolicy
        };
        .[0] as $j | .[1] as $p |
        {job: {name:$j.metadata.name, uid:$j.metadata.uid, kind:$j.kind,
            parallelism:$j.spec.parallelism, completions:$j.spec.completions, backoffLimit:$j.spec.backoffLimit},
         pod: {name:$p.metadata.name, uid:$p.metadata.uid, node:$p.spec.nodeName,
            job_uid: ([$p.metadata.ownerReferences[] | select(.controller == true and .kind == "Job" and .name == $j.metadata.name)][0].uid),
            build_container_id: ([$p.status.initContainerStatuses[] | select(.name == "build")][0].containerID),
            build_started_at: ([$p.status.initContainerStatuses[] | select(.name == "build")][0].state.running.startedAt),
            spec: ($p.spec | spec)}}' <<< "$selected"$'\n'"$pods" > "$out/k8s.json"
    jq -e '
        .job.kind == "Job" and .job.parallelism == 1 and .job.completions == 1 and .job.backoffLimit == 0
        and .job.uid == .pod.job_uid and (.pod.node | length > 0)
        and (.pod.build_container_id | test("^[a-z][a-z0-9-]*://[a-f0-9]+$")) and .pod.build_started_at != null
        and (.pod.spec | .restartPolicy == "Never" and (.hostUsers == false or .runtimeClassName != null)
            and [.init[].name] == ["fetch","build"] and [.regular[].name] == ["transfer"]
            and all((.init + .regular)[]; (.image | test("@sha256:[0-9a-f]{64}$")) and
                all(.resources.requests, .resources.limits; all(.cpu, .memory, .["ephemeral-storage"]; type == "string" and length > 0)))
            and ([.volumes[] | select(.emptyDir != null) | .name] | sort) ==
                ["bitbake","downloads","layers","output","sstate-mirror","tmp","work"]
            and (.init[1].volumeMounts | all(.[]; .name as $n |
                if (["bitbake", "layers", "downloads", "sstate-mirror"] | index($n)) != null then .readOnly == true
                else $n == "work" or $n == "tmp" end)))' "$out/k8s.json" >/dev/null ||
        provider_workloads_die 'unexpected Kubernetes Job layout or missing resource grant evidence'
    pod=$(jq -er '.pod.name' "$out/k8s.json")
    workspace=$(jq -er '.pod.uid' "$out/k8s.json")
    timeout "$run_timeout" kubectl --kubeconfig "$UBS_QA_PROVIDER_KUBECONFIG" \
        --namespace "$UBS_QA_PROVIDER_NAMESPACE" logs "$pod" -c build --follow > "$out/build.log" &
    log_pid=$!
    observed=$(provider_wave)
    jq -e --argjson id "$job_id" --argjson attempt "$attempt" --slurpfile before "$out/wave-before.json" '
        .plan_id > 0 and .generation > $before[0].generation
        and all($before[0].jobs[]; .job_id != $id)
        and ([.jobs[] | select(.job_id == $id and .attempt == $attempt and .cancel_requested == false)] |
            length) == 1' \
        <<< "$observed" > /dev/null || provider_workloads_die 'Kubernetes Job does not match the new attempt of the selected build wave'
    printf '%s\n' "$observed" > "$out/wave-active.json"
}

provider_frozen_input() {
    local out=$1 payload task request_sha domain requested
    # The companion is controller-owned immutable input, not a ticket Secret.
    # Keep only hashes and the observed root domain; do not persist local.conf or URLs.
    payload=$(provider_kget configmap "$job" -o json | jq -er --arg uid "$job_uid" '
        select(.immutable and any(.metadata.ownerReferences[]; .kind=="Job" and .uid==$uid))
        | .binaryData["input.gz"]' | base64 -d | gzip -dc)
    jq -e --argjson id "$job_id" --argjson attempt "$attempt" '.job_id == $id and .attempt == $attempt' \
        <<< "$payload" >/dev/null || provider_workloads_die 'ConfigMap attempt does not match Job'
    task=$(python3 -c 'import json,sys; sys.stdout.buffer.write(bytes(json.load(sys.stdin)["task"]))' <<< "$payload" |
        protoc -I "$proto_root" --decode=ubs.worker.v1.YoctoTask "$proto_root/ubs/worker/v1/session.proto")
    grep -Fxq '  release: YOCTO_RELEASE_SCARTHGAP' <<< "$task" || provider_workloads_die 'expected pinned Scarthgap task'
    grep -Fxq "units: \"$unit\"" <<< "$task" || provider_workloads_die 'immutable task does not include selected unit'
    requested=$(jq -er '.plan_id' "$out/wave-active.json")
    grep -Fxq "plan_id: $requested" <<< "$task" || provider_workloads_die 'task and public build wave use different plans'
    domain=$(awk '/^  domain_chain: / {print $2}' <<< "$task")
    [[ $domain == "$UBS_QA_PROVIDER_CACHE_DOMAIN" ]] || provider_workloads_die 'task not in the isolated root domain'
    request_sha=$(python3 -c 'import hashlib,json,sys; print(hashlib.sha256(bytes(json.load(sys.stdin)["request"])).hexdigest())' \
        <<< "$payload")
    # Public rebuild advances the plan generation. Plan bytes carry cache
    # observations and are not immutable recipe input to the BitBake build.
    input_sha=$({
        printf '%s\n' "$task" | awk '
            /^plan_id: / {next}
            /^inputs \{/ {block=$0; plan=0; next}
            block != "" {
                block=block "\n" $0
                if ($0 == "  kind: YOCTO_INPUT_KIND_PLAN") plan=1
                if ($0 == "}") {if (!plan) print block; block=""}
                next
            }
            {print}'
        printf '%s\n' "$request_sha"
    } | sha256sum)
    input_sha=${input_sha%% *}
    unit_count=$(grep -c '^units: ' <<< "$task")
    jq -n --argjson job_id "$job_id" --argjson attempt "$attempt" --arg workspace "$workspace" \
        --arg cache_domain "$domain" --arg input_sha256 "$input_sha" --arg project "$project" \
        --arg repository "$repository" --arg arch "$arch" --arg unit "$unit" \
        '{$job_id,$attempt,$workspace,$cache_domain,$input_sha256,$project,$repository,$arch,$unit}' > "$out/run.json"
}

provider_wait_terminal() {
    local out=$1 desired=$2 deadline=$((SECONDS + run_timeout)) state
    while :; do
        provider_wave > "$out/wave.json"
        state=$(jq -er --argjson id "$job_id" --argjson attempt "$attempt" --slurpfile active "$out/wave-active.json" '
            select(.plan_id == $active[0].plan_id and .generation == $active[0].generation) |
            .jobs[] | select(.job_id == $id and .attempt == $attempt) |
            if .cancel_requested then "aborted:" + .state else .state end' "$out/wave.json") ||
            provider_workloads_die 'selected attempt disappeared, was retried, or its wave moved'
        case "$desired:$state" in
            success:done | cancel:aborted:done | cancel:aborted:cancelled) break ;;
            *:failed | *:cancelled | cancel:done | success:aborted:*)
                provider_workloads_die "unexpected terminal state $state for $project/$unit" ;;
        esac
        (( SECONDS < deadline )) || provider_workloads_die "timed out waiting for $desired settlement ($state)"
        sleep 2
    done
    # Avoid treating an unverified log stream or missing file as a successful build.
    if ! wait "$log_pid" && [[ $desired == success ]]; then
        provider_workloads_die "build log stream failed for $pod"
    fi
    log_pid=
    [[ -s $out/build.log ]] || provider_workloads_die 'empty Kubernetes build log'
}

provider_kube_cleanup() {
    local out=$1 deadline=$((SECONDS + run_timeout))
    while :; do
        # Use names for companion objects; never print ticket Secrets or input data.
        provider_kget jobs,pods -l "$owner_selector" -o json |
            jq '{objects:[.items[] | {kind,name:.metadata.name,uid:.metadata.uid}]}' > "$out/k8s-cleanup.json"
        {
            provider_kget configmap "$job" --ignore-not-found -o name
            provider_kget secret "$job" --ignore-not-found -o name
        } > "$out/companions-after.txt"
        if jq -e '.objects == []' "$out/k8s-cleanup.json" >/dev/null && [[ ! -s $out/companions-after.txt ]]; then
            break
        fi
        (( SECONDS < deadline )) || provider_workloads_die "Kubernetes Job, Pod or companions still present for $job"
        sleep 2
    done
}

provider_publication() {
    local out=$1 projection=$2 records name size mtime etag digest file
    mkdir -p -- "$out/artifacts"
    provider_obs GET "$unit_path" > "$out/binaries.xml"
    records=$(python3 - "$out/binaries.xml" <<'PY'
import re, sys
from xml.etree import ElementTree as ET

root = ET.parse(sys.argv[1]).getroot()
assert root.tag == 'binarylist', root.tag
seen = set()
for binary in root.findall('binary'):
    name = binary.attrib['filename']
    assert re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9._+\-]*', name) and name not in seen, 'bad artifact name'
    seen.add(name)
    size, mtime = int(binary.attrib['size']), int(binary.attrib['mtime'])
    assert size > 0 and mtime > 0, name
    print(name, size, mtime, sep='\t')
PY
    )
    : > "$out/digests.tsv"
    if [[ -n $records ]]; then
        while IFS=$'\t' read -r name size mtime; do
            file=$out/artifacts/$name
            etag=$(provider_obs GET "$unit_path/${name//+/%2B}" --dump-header - --output "$file" |
                awk 'tolower($1)=="etag:" {gsub(/\r/, "", $2); tag=$2} END {print tag}')
            digest=$(sha256sum -- "$file")
            digest=${digest%% *}
            [[ $etag == \""$digest"\" && $(stat -c '%s' -- "$file") == "$size" ]] ||
                provider_workloads_die "publication digest or byte count mismatch for $name"
            printf '%s\t%s\t%s\n' "$name" "$digest" "$mtime" >> "$out/digests.tsv"
        done <<< "$records"
    fi
    jq -RnS '[inputs | split("\t") | {key:.[0], value:.[1]}] | from_entries' < "$out/digests.tsv" > "$projection"
}

provider_result() {
    local file=$1 code=$2
    provider_obs GET "$result_path" > "$file"
    python3 - "$file" "$project" "$repository" "$arch" "$unit" "$code" <<'PY'
import sys
from xml.etree import ElementTree as ET

path, project, repo, arch, unit, code = sys.argv[1:]
root = ET.parse(path).getroot()
statuses = [s.attrib['code'] for r in root.findall('result')
            if (r.get('project'), r.get('repository'), r.get('arch')) == (project, repo, arch)
            for s in r.findall('status') if s.get('package') == unit]
assert statuses == [code], (unit, statuses, code)
PY
}

provider_repository_get() {
    local path=$1
    curl --disable --proto '=https' --silent --show-error --fail --max-time 45 \
        "${curl_ca[@]}" "$download_root/${project//:/:\/}/$repository/$arch/$path"
}

provider_repository_target() {
    provider_repository_get build-manifest.json |
        jq -eS --arg unit "$unit" '
            select(.schema == "ubs.yocto.build-manifest/1") |
            [.targets[] | select(.unit == $unit) | {origin,artifacts}] |
            select(length == 1) | .[0]'
}

provider_repository_success() {
    local out=$1 digest=$2 deadline=$((SECONDS + run_timeout)) path actual
    while :; do
        if provider_repository_target > "$out/repository-publication.json" &&
            jq -e --argjson id "$job_id" --argjson attempt "$attempt" --arg digest "$digest" \
                --slurpfile wave "$out/wave.json" '
                .origin.job == $id and .origin.attempt == $attempt and .origin.plan_id == $wave[0].plan_id
                and ([.artifacts[] | select(.sha256 == $digest)] | length) == 1' \
                "$out/repository-publication.json" >/dev/null; then
            break
        fi
        (( SECONDS < deadline )) || provider_workloads_die 'publisher did not expose the artifact for the selected attempt'
        sleep 2
    done
    path=$(jq -er --arg digest "$digest" '.artifacts[] | select(.sha256 == $digest) | .path' \
        "$out/repository-publication.json")
    [[ $path =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]*(/[a-zA-Z0-9][a-zA-Z0-9._-]*)+$ ]] ||
        provider_workloads_die 'unexpected repository artifact path'
    actual=$(provider_repository_get "$path" | sha256sum)
    [[ ${actual%% *} == "$digest" ]] || provider_workloads_die 'published repository bytes differ from the API artifact'
}

provider_success() {
    local out=$1 before after finished digest
    provider_wait_terminal "$out" success
    provider_kube_cleanup "$out"
    provider_result "$out/result.xml" succeeded
    provider_obs GET "$unit_path/_history" > "$out/history.xml"
    before=$(provider_history "$out/history-before.xml" count)
    after=$(provider_history "$out/history.xml" count)
    finished=$(provider_history "$out/history.xml" time)
    (( after == before + 1 )) || provider_workloads_die 'expected exactly one new successful build history entry'
    provider_obs GET "$unit_path/_log?lastsucceeded=1&nostream=1" > "$out/public.log"
    [[ -s $out/public.log ]] || provider_workloads_die 'expected public per-unit build log'
    provider_publication "$out" "$out/publication.json"
    digest=$(jq -er --arg name "$UBS_QA_PROVIDER_ARTIFACT" '.[$name] | select(length == 64)' "$out/publication.json") ||
        provider_workloads_die 'expected artifact missing from public binary list'
    awk -F '\t' -v finish="$finished" '$3 != finish {bad=1} END {exit (NR == 0 || bad)}' "$out/digests.tsv" ||
        provider_workloads_die 'artifact listing is not from the latest successful attempt'
    provider_repository_success "$out" "$digest"
    ln -- "$out/artifacts/$UBS_QA_PROVIDER_ARTIFACT" "$out/artifact"
    jq --arg digest "$digest" '. + {artifact_sha256:$digest}' "$out/run.json" > "$out/run-complete.json"
    mv -- "$out/run-complete.json" "$out/run.json"
    pending_command=
}

provider_yocto() (
    local run_timeout owner_selector proto_root download_root project repository arch unit unit_path wave_path result_path command_path
    local job job_uid job_id attempt pod workspace input_sha unit_count
    local log_pid='' pending_command='' root=$evidence/yocto
    local -a curl_ca
    provider_yocto_prereqs
    trap 'provider_exit "$?"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    provider_target "$UBS_QA_PROVIDER_YOCTO_PROJECT" "$UBS_QA_PROVIDER_YOCTO_UNIT"
    mkdir -- "$root"
    provider_cache_probe > "$root/cache-before.json"
    jq -e '.sstate_objects == 0' "$root/cache-before.json" >/dev/null ||
        provider_workloads_die 'the cold build requires a verified empty, unshared root sstate domain'
    provider_start "$root/cold"
    provider_frozen_input "$root/cold"
    provider_success "$root/cold"
    provider_cache_probe > "$root/cache-after-cold.json"
    jq -e '.sstate_objects > 0' "$root/cache-after-cold.json" >/dev/null ||
        provider_workloads_die 'the cold build did not write sstate to the isolated domain'
    provider_start "$root/warm"
    provider_frozen_input "$root/warm"
    jq -e --slurpfile cold "$root/cold/run.json" '
        .input_sha256 == $cold[0].input_sha256 and .cache_domain == $cold[0].cache_domain
        and .workspace != $cold[0].workspace and .job_id != $cold[0].job_id' "$root/warm/run.json" >/dev/null ||
        provider_workloads_die 'warm build did not use the same frozen input in a fresh workspace'
    provider_success "$root/warm"
    cmp -s -- "$root/cold/artifact" "$root/warm/artifact" ||
        provider_workloads_die 'cold and warm publication bytes differ'
    (cd -- "$repo_root" && UBS_QA_PROVIDER_REPLAY="$evidence" \
        cargo test --locked -p ubs-qa --test e2e_provider live_yocto -- --ignored --exact)
)

provider_cache_probe() {
    timeout 30 "$UBS_QA_PROVIDER_LAB_PROBE" cache "$UBS_QA_PROVIDER_CACHE_DOMAIN" | jq -e \
        --argjson domain "$UBS_QA_PROVIDER_CACHE_DOMAIN" '
        {domain_id, ancestor_ids, sstate_objects} |
        select(.domain_id == $domain and .ancestor_ids == [] and
            (.sstate_objects | type == "number" and . >= 0 and . == floor))' ||
        provider_workloads_die 'invalid isolated cache domain observation from lab probe'
}

provider_node_probe() {
    local k8s=$1 out=$2 status=$3 node container pod_uid
    node=$(jq -er '.pod.node' "$k8s")
    container=$(jq -er '.pod.build_container_id' "$k8s")
    pod_uid=$(jq -er '.pod.uid' "$k8s")
    timeout 30 "$UBS_QA_PROVIDER_LAB_PROBE" attempt "$node" "$pod_uid" "$container" "$job_id" "$attempt" |
        jq -e --arg node "$node" --arg pod "$pod_uid" --arg container "$container" \
            --argjson id "$job_id" --argjson attempt "$attempt" '
            {node,pod_uid,container_id,job_id,attempt,container_present,sandbox_present,
             pod_dir,work_dir,pod_dir_exists,work_dir_exists,controller_attempt_dirs,
             controller_uid,controller_container_id,slots} |
            select(.node == $node and .pod_uid == $pod and .container_id == $container and
                .job_id == $id and .attempt == $attempt and .slots == 1 and
                (.pod_dir | endswith("/pods/" + $pod)) and
                .work_dir == (.pod_dir + "/volumes/kubernetes.io~empty-dir/work") and
                (.controller_uid|type == "string" and length > 0) and
                (.controller_container_id|type == "string" and length > 0))' > "$out" ||
        provider_workloads_die 'invalid scoped CRI or filesystem observation from lab probe'
    jq -e --arg status "$status" '
        if $status == "present" then .container_present == true and .sandbox_present == true and
            .pod_dir_exists == true and .work_dir_exists == true and
            (.controller_attempt_dirs | type == "array" and length > 0 and all(.[]; startswith("/")))
        else .container_present == false and .sandbox_present == false and .pod_dir_exists == false and
            .work_dir_exists == false and .controller_attempt_dirs == [] end' "$out" >/dev/null
}

provider_cancel() (
    local run_timeout owner_selector proto_root download_root project repository arch unit unit_path wave_path result_path command_path
    local job job_uid job_id attempt pod workspace input_sha unit_count deadline
    local log_pid='' pending_command='' root=$evidence/cancel
    local -a curl_ca
    provider_yocto_prereqs
    : "${UBS_QA_PROVIDER_CANCEL_PROJECT:?set an idle single-unit cancellation project}"
    : "${UBS_QA_PROVIDER_CANCEL_UNIT:?set the long-running cancellation unit}"
    : "${UBS_QA_PROVIDER_CANCEL_MARKER:?set the fixed native BitBake Running task marker for the held task}"
    [[ $UBS_QA_PROVIDER_CANCEL_PROJECT != "$UBS_QA_PROVIDER_YOCTO_PROJECT" &&
        $UBS_QA_PROVIDER_CANCEL_MARKER =~ ^[a-zA-Z0-9_.+-]+\.bb:do_[a-zA-Z0-9_]+$ ]] ||
        provider_workloads_die 'use a separate cancel project and a native BitBake recipe.bb:do_task marker'
    trap 'provider_exit "$?"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkdir -- "$root"
    provider_target "$UBS_QA_PROVIDER_CANCEL_PROJECT" "$UBS_QA_PROVIDER_CANCEL_UNIT"
    provider_publication "$root/public-before" "$root/before.json"
    provider_repository_target > "$root/repository-before.json" ||
        provider_workloads_die 'stage a settled publisher baseline for the cancellation composition'
    provider_start "$root"
    provider_frozen_input "$root"
    [[ $unit_count == 1 ]] || provider_workloads_die 'cancel requires a single-member build task'
    deadline=$((SECONDS + run_timeout))
    while ! awk -v marker="$UBS_QA_PROVIDER_CANCEL_MARKER" '
        /Running task/ && index($0, marker) {found=1; exit} END {exit !found}' "$root/build.log"; do
        (( SECONDS < deadline )) || provider_workloads_die 'the reviewed cancellation task did not begin'
        sleep 1
    done
    provider_node_probe "$root/k8s.json" "$root/node-active.json" present ||
        provider_workloads_die 'cancel target not observed on the node and controller during build'
    provider_kget pod "$pod" -o json | jq -e --arg uid "$workspace" '
        .metadata.uid == $uid and any(.status.initContainerStatuses[]; .name == "build" and .state.running != null)
        and all(.status.containerStatuses[]?; .name != "transfer" or (.state.running == null and .state.terminated == null))' >/dev/null ||
        provider_workloads_die 'cancel must be issued while the same build container is still running'
    provider_obs POST "$command_path&cmd=abortbuild" > "$root/abort.xml"
    provider_wait_terminal "$root" cancel
    provider_kube_cleanup "$root"
    deadline=$((SECONDS + run_timeout))
    until provider_node_probe "$root/k8s.json" "$root/node-cleanup.json" absent; do
        (( SECONDS < deadline )) || provider_workloads_die 'cancelled container or attempt directories did not disappear'
        sleep 2
    done
    provider_result "$root/result.xml" failed
    provider_publication "$root/public-after-cancel" "$root/after-cancel.json"
    if ! cmp -s -- "$root/before.json" "$root/after-cancel.json" ||
        ! cmp -s -- "$root/public-before/digests.tsv" "$root/public-after-cancel/digests.tsv"; then
        provider_workloads_die 'cancelled attempt changed the publication'
    fi
    pending_command=

    provider_target "$UBS_QA_PROVIDER_YOCTO_PROJECT" "$UBS_QA_PROVIDER_YOCTO_UNIT"
    provider_start "$root/recovery"
    provider_frozen_input "$root/recovery"
    provider_node_probe "$root/recovery/k8s.json" "$root/recovery/node-active.json" present ||
        provider_workloads_die 'could not bind recovery to the running controller and its one slot'
    jq -e --slurpfile active "$root/node-active.json" --slurpfile clean "$root/node-cleanup.json" '
        .controller_uid == $active[0].controller_uid and .controller_uid == $clean[0].controller_uid and
        .controller_container_id == $active[0].controller_container_id and
        .controller_container_id == $clean[0].controller_container_id and
        .pod_uid != $active[0].pod_uid and .job_id != $active[0].job_id' "$root/recovery/node-active.json" >/dev/null ||
        provider_workloads_die 'recovery did not reuse the same single-slot controller incarnation'
    provider_success "$root/recovery"

    provider_target "$UBS_QA_PROVIDER_CANCEL_PROJECT" "$UBS_QA_PROVIDER_CANCEL_UNIT"
    provider_wave > "$root/wave-after-recovery.json"
    jq -e --slurpfile settled "$root/wave.json" '. == $settled[0]' "$root/wave-after-recovery.json" >/dev/null ||
        provider_workloads_die 'cancelled build wave changed during the subsequent healthy round'
    provider_obs GET "$unit_path/_history" > "$root/history.xml"
    cmp -s -- "$root/history-before.xml" "$root/history.xml" ||
        provider_workloads_die 'cancelled target acquired new success history'
    provider_publication "$root/public-after-recovery" "$root/after.json"
    provider_repository_target > "$root/repository-after.json"
    if ! cmp -s -- "$root/before.json" "$root/after.json" ||
        ! cmp -s -- "$root/public-before/digests.tsv" "$root/public-after-recovery/digests.tsv" ||
        ! cmp -s -- "$root/repository-before.json" "$root/repository-after.json"; then
        provider_workloads_die 'late publication after cancellation'
    fi
    (cd -- "$repo_root" && UBS_QA_PROVIDER_REPLAY="$evidence" \
        cargo test --locked -p ubs-qa --test e2e_provider live_cancel -- --ignored --exact)
)
