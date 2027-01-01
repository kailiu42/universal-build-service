#!/usr/bin/env bash
# shellcheck disable=SC2154 # repo_root and evidence are provided by provider.sh.
# Sourced by provider.sh. Live host prerequisites and collector contract:
# provider-bootstrap.md. Keep all environment-specific writes in the lab.

provider_boot_die() { printf 'provider: %s\n' "$*" >&2; exit 1; }

provider_boot_init() {
    set +x
    set -euo pipefail
    umask 077
    export LC_ALL=C
    local command
    for command in jq xmllint python3 timeout rpm rpm2cpio cpio sha256sum systemd-detect-virt; do
        command -v "$command" >/dev/null || provider_boot_die "missing $command"
    done
    [[ $(uname -sm) == 'Linux x86_64' && -c /dev/kvm && -c /dev/vhost-vsock ]] ||
        provider_boot_die 'physical Linux x86_64 with KVM and vhost-vsock is required'
    if systemd-detect-virt --quiet; then
        provider_boot_die 'use a physical Linux x86_64 host, not a VM or container'
    fi
    (( EUID != 0 )) || provider_boot_die 'run as an unprivileged lab user'
    [[ $lab == /* && -O $lab && ! -L $lab && $(stat -c '%a' "$lab") == 700 &&
        -f $lab/$1.json && ! -L $lab/$1.json && -f $hook && -x $hook && ! -L $hook ]] ||
        provider_boot_die "set UBS_QA_PROVIDER_LAB to a private lab with $1.json and executable bootstrap-lab"
    config=$lab/$1.json
    jq -e '.schema == 1 and .authorization == "disposable-physical-host"' "$config" >/dev/null ||
        provider_boot_die 'an explicitly authorized disposable physical-host lab is required'
    ubsc=$(provider_boot_get ubsc)
    oscrc=$(provider_boot_get oscrc)
    api=$(provider_boot_get api)
    limit=$(provider_boot_get timeout)
    [[ $ubsc == /* && -f $ubsc && -x $ubsc && $oscrc == /* && -f $oscrc && -r $oscrc ]] ||
        provider_boot_die 'set absolute paths to the deployed ubsc and its private API config'
    [[ $api =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?$ &&
        $limit =~ ^[1-9][0-9]{0,4}$ ]] ||
        provider_boot_die 'configure a credential-free HTTPS API origin and a positive timeout in seconds'
    mkdir -- "$work"
    sha256sum <"$ubsc" | cut -d' ' -f1 >"$work/ubsc.sha256"
}

provider_boot_get() {
    jq -er --arg key "$1" '.[$key] | strings | select(length > 0)' "$config" ||
        provider_boot_die "missing $1 in lab configuration"
}

provider_boot_hook() {
    timeout "$limit" "$hook" "$@" >/dev/null 2>&1 ||
        provider_boot_die "bootstrap-lab $1 failed; inspect the private lab diagnostics"
}

provider_boot_cli() { timeout "$limit" "$ubsc" --config "$oscrc" -A "$api" "$@"; }
provider_boot_api() { provider_boot_cli api "$@"; }
provider_boot_xml() { xmllint --nonet --xpath "$1" "$2"; }
provider_boot_sha() { sha256sum <"$1" | cut -d' ' -f1; }

provider_boot_digest() {
    [[ $1 =~ ^[a-f0-9]{64}$ ]] || provider_boot_die 'expected a lowercase SHA-256 lock'
}

provider_boot_token() {
    [[ $1 =~ ^[A-Za-z0-9][A-Za-z0-9_.:-]*$ ]] || provider_boot_die "invalid $2"
}

provider_boot_db() {
    # The lab connection is deliberately read-only and uses a file, never a URL or password argument.
    PGSERVICEFILE="$db_service" PGSERVICE=ubs-provider-qa timeout "$limit" \
        psql -XqAtw -v ON_ERROR_STOP=1 -v project="$1" -v package="$2" \
        -v podman_worker="$podman_worker" -v kvm_worker="$kvm_worker" \
        -v podman_pool="$podman_pool" -v kvm_pool="$kvm_pool" >"$3" <<'SQL'
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '10s';
SELECT jsonb_build_object(
    'jobs', (SELECT coalesce(jsonb_agg(to_jsonb(j) ORDER BY j.id), '[]'::jsonb) FROM (
        SELECT b.id, b.attempt, b.worker_id, b.state, b.srcmd5, b.buildinfo, b.result, b.bcnt, b.reason,
               b.committed_lease_id, encode(b.manifest_digest, 'hex') AS manifest_sha256
        FROM build_jobs b JOIN repositories r ON r.id = b.repository_id
        JOIN projects p ON p.id = r.project_id
        WHERE p.name = :'project' AND p.deleted_at IS NULL AND r.name = 'standard'
          AND b.arch = 'x86_64' AND b.package_name = :'package' AND b.kind = 'package'
    ) j),
    'active', (SELECT count(*) FROM build_jobs WHERE lease_id IS NOT NULL
               AND worker_id IN (:'podman_worker', :'kvm_worker')),
    'policy', (SELECT jsonb_build_object(
         'isolation_policy', coalesce(pkg.isolation_policy, prj.isolation_policy),
         'worker_pool', coalesce(pkg.worker_pool, prj.worker_pool))
        FROM projects p JOIN packages k ON k.project_id = p.id
        LEFT JOIN resource_policies prj ON (prj.project_id = p.id AND prj.package_id IS NULL)
        LEFT JOIN resource_policies pkg ON (pkg.project_id = p.id AND pkg.package_id = k.id)
        WHERE p.name = :'project' AND p.deleted_at IS NULL AND k.name = :'package'
          AND k.deleted_at IS NULL),
    'workers', (SELECT coalesce(jsonb_agg(to_jsonb(w) ORDER BY w.worker_id), '[]'::jsonb) FROM (
        SELECT worker_id, pool, sandbox, slots, host_arch FROM workers
        WHERE worker_id IN (:'podman_worker', :'kvm_worker')
          OR pool IN (:'podman_pool', :'kvm_pool')
    ) w));
COMMIT;
SQL
}

provider_boot_switch() {
    local action=$1 backend=$2 unit=$3 worker=$4 other=$5 dir=$6
    if [[ $action == start ]]; then
        active_backend=$backend active_unit=$unit
    fi
    provider_boot_hook "$action" "$backend" "$unit"
    local deadline=$((SECONDS + limit)) active
    while (( SECONDS < deadline )); do
        timeout "$limit" systemctl show --property=ActiveState,MainPID,User -- "$unit" >"$dir/unit-$action.txt"
        provider_boot_api /build/_workerstatus >"$dir/workers-$action.xml"
        [[ $(provider_boot_xml "count(/workerstatus/*[self::idle or self::building][@workerid='$other'])" \
            "$dir/workers-$action.xml") == 0 ]] || provider_boot_die 'other worker is still connected'
        active=$(provider_boot_xml "count(/workerstatus/*[self::idle or self::building][@workerid='$worker'])" \
            "$dir/workers-$action.xml")
        case $action in
            start)
                if [[ $active != 0 ]] && grep -Fxq 'ActiveState=active' "$dir/unit-$action.txt"; then
                    grep -Eq '^MainPID=[1-9][0-9]*$' "$dir/unit-$action.txt" ||
                        provider_boot_die 'active worker has no local MainPID'
                    if [[ $backend == podman ]]; then
                        [[ $(sed -n 's/^User=//p' "$dir/unit-$action.txt") == "$podman_account" ]] ||
                            provider_boot_die 'Podman service is not running as its dedicated nonroot account'
                    fi
                    return
                fi ;;
            stop)
                if [[ $active == 0 ]] && grep -Fxq 'ActiveState=inactive' "$dir/unit-$action.txt" &&
                    grep -Fxq 'MainPID=0' "$dir/unit-$action.txt"; then
                    provider_boot_db "$bootstrap_project" kernel-ubs "$dir/drained.json"
                    jq -e '.active == 0' "$dir/drained.json" >/dev/null ||
                        provider_boot_die 'worker leases remain after drain'
                    active_backend='' active_unit=''
                    return
                fi ;;
        esac
        sleep 2
    done
    provider_boot_die "$backend did not $action cleanly"
}

provider_boot_observe() {
    case $1 in
        start) observer=$2; provider_boot_hook observe-start "$2" "$3" ;;
        stop) provider_boot_hook observe-stop "$2" "$3"; observer= ;;
    esac
}

provider_boot_cleanup() {
    local rc=$?
    trap - EXIT
    if [[ -n $observer ]]; then
        timeout "$limit" "$hook" observe-stop "$observer" "$work/$observer" >/dev/null 2>&1 ||
            printf 'provider: stop the remaining %s observer manually\n' "$observer" >&2
    fi
    if [[ -n $active_backend ]]; then
        timeout "$limit" "$hook" stop "$active_backend" "$active_unit" >/dev/null 2>&1 ||
            printf 'provider: drain %s manually\n' "$active_backend" >&2
    fi
    exit "$rc"
}

provider_boot_snapshot() {
    local project=$1 package=$2 dir=$3 previous=$4 worker=$5 backend=$6 pool=$7
    local base="/build/$project/standard/x86_64/$package" deadline=$((SECONDS + limit)) job='' result
    while (( SECONDS < deadline )); do
        provider_boot_db "$project" "$package" "$dir/db.json"
        job=$(jq -c --argjson old "$previous" \
            '.jobs | map(select(.id > $old)) | last // empty' "$dir/db.json")
        provider_boot_api "/build/$project/_result?repository=standard&arch=x86_64&package=$package" \
            >"$dir/result.xml"
        result="/resultlist/result[@project='$project'][@repository='standard'][@arch='x86_64']"
        if [[ -n $job ]]; then
            case $(jq -r '.state + ":" + (.result // "")' <<<"$job") in
                done:succeeded)
                    if [[ $(provider_boot_xml "count(${result}[@code='published']/status[@package='$package'][@code='succeeded'])" \
                        "$dir/result.xml") == 1 ]]; then
                        break
                    fi ;;
                failed:*|cancelled:*|*:failed)
                    provider_boot_die "$project/$package: new job failed or was cancelled" ;;
            esac
        fi
        sleep 2
    done
    (( SECONDS < deadline )) || provider_boot_die "$project/$package did not publish a new successful job"
    jq -e --arg worker "$worker" \
        '.worker_id == $worker and .attempt > 0 and .committed_lease_id > 0' <<<"$job" >/dev/null ||
        provider_boot_die "$project/$package settled on the wrong worker or without a committed lease"
    local isolation=$backend
    if [[ $backend == podman ]]; then isolation=any; fi
    jq -e --arg worker "$worker" --arg backend "$backend" --arg pool "$pool" --arg isolation "$isolation" '
        .policy == {isolation_policy: $isolation, worker_pool: $pool} and
        ([.workers[] | select(.pool == $pool)] | length == 1 and any(
            .worker_id == $worker and .sandbox == $backend and .host_arch == "x86_64" and .slots == 1))
    ' "$dir/db.json" >/dev/null ||
        provider_boot_die "$project/$package lacks the required isolation and dedicated single-slot pool"
    jq -S . <<<"$job" >"$dir/job.json"
    jq -er .buildinfo <<<"$job" >"$dir/frozen.xml"
    provider_boot_api "/build/$project/standard/x86_64/_jobhistory?package=$package" >"$dir/history.xml"
    provider_boot_api "/build/$project/standard/_buildconfig" >"$dir/buildconfig"
    provider_boot_api "$base/_buildinfo" >"$dir/buildinfo.xml"
    provider_boot_api "$base/_log?nostream=1" >"$dir/build.log"
    provider_boot_api "$base" >"$dir/binaries.xml"
}

provider_boot_binary() {
    local project=$1 package=$2 dir=$3 filename entry size version_release
    # Reject subpackages of the target (e.g. hello-debuginfo), rather than
    # relying on whether the distro's build enables debug output.
    version_release="substring-after(@filename,'$package-')"
    entry="/binarylist/binary[starts-with(@filename,'$package-')][contains(@filename,'.x86_64.rpm')][not(contains(substring-after($version_release,'-'),'-'))]"
    [[ $(provider_boot_xml "count($entry)" "$dir/binaries.xml") == 1 ]] ||
        provider_boot_die "$project/$package must have exactly one matching binary RPM"
    filename=$(provider_boot_xml "string($entry/@filename)" "$dir/binaries.xml")
    [[ $filename =~ ^[A-Za-z0-9_.+~^-]+\.x86_64\.rpm$ ]] || provider_boot_die 'invalid binary filename'
    size=$(provider_boot_xml "string($entry/@size)" "$dir/binaries.xml")
    provider_boot_api "/build/$project/standard/x86_64/$package/$filename" >"$dir/$filename"
    [[ -s $dir/$filename && $(stat -c %s "$dir/$filename") == "$size" ]] ||
        provider_boot_die 'downloaded binary differs from public inventory'
    [[ $(rpm -qp --qf '%{NAME} %{ARCH}' "$dir/$filename") == "$package x86_64" ]] ||
        provider_boot_die 'wrong downloaded binary RPM identity'
    printf '%s\n' "$filename"
}

provider_boot_pin() {
    local xml=$1 object=$2 binary=$3 node
    node='/buildinfo/bdep[@name="kernel-ubs"]'
    [[ $(provider_boot_xml "count($node)" "$xml") == 1 &&
        $(provider_boot_xml 'count(/buildinfo/bdep[@vminstall="1"][@name="kernel-obs-build"])' "$xml") == 0 &&
        $(provider_boot_xml "count(${node}[@vminstall='1'][@project='UBS:Bootstrap'][@repository='standard'][@arch='x86_64'])" "$xml") == 1 ]] ||
        provider_boot_die 'expected one native kernel-ubs VMinstall dependency from UBS:Bootstrap/standard'
    [[ $(provider_boot_xml "string($node/@binary)" "$xml") == "$binary" ]] ||
        provider_boot_die 'VMinstall names a different boot RPM'
    if [[ -n $object ]]; then
        [[ $(provider_boot_xml "string($node/@annotation)" "$xml") =~ ^ubs-(bootstrap|buildtime-rpm)-sha256:${object}$ ]] ||
            provider_boot_die 'frozen VMinstall digest differs from the published RPM'
    fi
}

provider_boot_source() {
    local dir=$1 source_rev file
    source_rev=$(jq -er '.srcmd5 | select(test("^[a-f0-9]{32}$"))' "$dir/job.json")
    provider_boot_api "/source/UBS:Bootstrap/kernel-ubs?rev=$source_rev" >"$dir/source.xml"
    [[ $(provider_boot_xml 'count(/directory/entry)' "$dir/source.xml") == 3 ]] ||
        provider_boot_die 'bootstrap revision must contain only the three source files'
    for file in kernel-ubs.spec build-images.sh dracut.conf; do
        provider_boot_api "/source/UBS:Bootstrap/kernel-ubs/$file?rev=$source_rev" >"$dir/$file"
        cmp -s -- "$dir/$file" "$repo_root/deploy/worker/kernel-ubs/rpm/$file" ||
            provider_boot_die "bootstrap $file differs from the checked-in recipe"
    done
}

provider_boot_kernel() {
    local dir=$1 upstream=$2 digest=$3 origin=$4 filename member kernel release base
    local dep='/buildinfo/bdep[@name="kernel-default"]'
    provider_boot_source "$dir"
    provider_boot_api /source/SUSE:SLFO:1.2/_config >"$dir/slfo.prjconf"
    provider_boot_api /source/UBS:Bootstrap/_config >"$dir/bootstrap.prjconf"
    if ! cmp -s -- "$dir/slfo.prjconf" "$repo_root/deploy/staging/seed/slfo.prjconf" ||
        ! cmp -s -- "$dir/bootstrap.prjconf" "$repo_root/deploy/staging/seed/bootstrap.prjconf"; then
        provider_boot_die 'bootstrap or SLFO config differs from the reviewed VM-free seed'
    fi
    provider_boot_api /source/UBS:Bootstrap/_meta >"$dir/bootstrap-meta.xml"
    local path='/project[@name="UBS:Bootstrap"]/repository[@name="standard"]/path'
    [[ $(provider_boot_xml "count(${path}[1][@project='${origin%/*}'][@repository='${origin##*/}'])" \
        "$dir/bootstrap-meta.xml") == 1 &&
        $(provider_boot_xml "count(${path}[@project='SUSE:SLFO:1.2'][@repository='standard'])" \
            "$dir/bootstrap-meta.xml") == 1 ]] ||
        provider_boot_die 'bootstrap path is not led by the reviewed upstream layer with SLFO available'
    ! grep -Eiq '^[[:space:]]*vminstall[[:space:]]*:' "$dir/buildconfig" ||
        provider_boot_die 'bootstrap buildconfig is not VM-free'
    for base in frozen buildinfo; do
        [[ $(provider_boot_xml 'count(/buildinfo/bdep[@vminstall="1" or @name="kernel-ubs" or @name="kernel-obs-build"])' "$dir/$base.xml") == 0 &&
            $(provider_boot_xml "count($dep)" "$dir/$base.xml") == 1 &&
            $(provider_boot_xml "count(${dep}[@arch='x86_64'][@project='${origin%/*}'][@repository='${origin##*/}'])" \
                "$dir/$base.xml") == 1 ]] || provider_boot_die 'bootstrap resolved the wrong upstream kernel or a VM input'
    done
    [[ $(provider_boot_xml "string($dep/@annotation)" "$dir/frozen.xml") =~ ^ubs-(rebuild|buildtime-rpm)-sha256:${digest}$ ]] ||
        provider_boot_die 'bootstrap freeze lacks the exact upstream kernel object'
    local tracked='/buildinfo/bdep[not(@repoarch="src")][not(starts-with(@name,"container:"))][not(@notmeta="1")]'
    local annotated='starts-with(@annotation,"ubs-rebuild-sha256:") or starts-with(@annotation,"ubs-buildtime-rpm-sha256:")'
    [[ $(provider_boot_xml "count($tracked)" "$dir/frozen.xml") -gt 1 &&
        $(provider_boot_xml "count(${tracked}[not($annotated)])" "$dir/frozen.xml") == 0 ]] ||
        provider_boot_die 'bootstrap tracked dependencies lack frozen RPM objects'
    filename=$(provider_boot_binary "$bootstrap_project" kernel-ubs "$dir")
    printf '%s\n' "$filename" >"$dir/rpm-name"
    timeout "$limit" curl --disable --fail --silent --proto '=https' --max-redirs 0 \
        --output "$dir/published.rpm" "$download/$filename"
    cmp -s -- "$dir/$filename" "$dir/published.rpm" ||
        provider_boot_die 'public download and build API return different boot RPM bytes'
    base=$(provider_boot_sha "$dir/$filename")
    bash "$repo_root/crates/ubs-qa/e2e/native-kvm.sh" kernel-inventory \
        "$dir" "$dir/$filename" "$download/$filename" "$base"
    rpm -qp --qf '[%{FILEMODES:perms} %{FILENAMES}\n]' "$dir/$filename" >"$dir/rpm-files"
    [[ $(LC_ALL=C sort "$dir/rpm-files") == $'-rw-r--r-- /.build.initrd.kvm\n-rw-r--r-- /.build.kernel.kvm' ]] ||
        provider_boot_die 'boot RPM has unexpected payload members or modes'
    # Derive release from the selected upstream RPM and require byte identity with its vmlinuz.
    rpm2cpio "$upstream" | cpio --quiet -it >"$dir/upstream-members"
    member=$(grep -Ex '(\./|/)?usr/lib/modules/[^/]+-default/vmlinuz' "$dir/upstream-members")
    [[ -n $member && $member != *$'\n'* ]] || provider_boot_die 'upstream RPM has no unique vmlinuz'
    kernel=$(rpm2cpio "$upstream" | cpio --quiet -i --to-stdout -- "$member" | sha256sum | cut -d' ' -f1)
    [[ $kernel == "$(provider_boot_member_sha "$dir" .build.kernel.kvm)" ]] ||
        provider_boot_die 'published kernel differs from the locked upstream kernel'
    release=${member%/vmlinuz}
    printf '%s\n' "${release##*/}" >"$dir/release"
    printf '%s\n' "$base" >"$dir/rpm.sha256"
}

provider_boot_member_sha() {
    awk -v member="$2" '$2 == member { print $1 }' "$1/initrd-inventory/SHA256SUMS"
}

provider_boot_container() {
    local dir=$1 id attempt owner
    owner=ubs-$(printf '%s' "$podman_workspace" | sha256sum | cut -d' ' -f1)
    jq -e '.host.security.rootless == true and .host.cgroupVersion == "v2"' \
        "$dir/podman-info.json" >/dev/null ||
        provider_boot_die 'missing rootless cgroup-v2 Podman evidence'
    jq -e --arg workspace "$podman_workspace" --arg image "$podman_image" --arg owner "$owner" '
        length == 1 and (.[0] |
        .State.Running == true and .HostConfig.Privileged == false and
        .HostConfig.NetworkMode == "none" and
        ((.HostConfig.Devices // []) | length == 0) and
        (.HostConfig.UsernsMode | test("^auto(:|$)")) and
        (.Image | ltrimstr("sha256:")) == $image and
        any(.Mounts[]; .Destination == "/objects" and .RW == false and
              (.Source | startswith($workspace + "/0/input/"))) and
        any(.Mounts[]; .Destination == "/buildroot" and .RW == true and .Source == ($workspace + "/0/root")) and
        ([.Mounts[].Destination] | sort) == ["/buildroot", "/objects"] and
        .Config.Labels["io.universalbuildservice.worker-owner"] == $owner)
    ' "$dir/podman-inspect.json" >/dev/null ||
        provider_boot_die 'missing live evidence of the expected offline, isolated package container'
    id=$(jq -er .id "$dir/job.json")
    attempt=$(jq -er .attempt "$dir/job.json")
    jq -es --argjson id "$id" --argjson attempt "$attempt" '
        any(.[].fields; .message == "accepted recipe check policy" and .job_id == $id and
            .attempt == $attempt and .engine == "rootless-podman")
    ' "$dir/worker.jsonl" >/dev/null ||
        provider_boot_die 'Podman worker did not accept the committed bootstrap attempt'
    [[ $(provider_boot_xml "count(/workerstatus/building[@workerid='$podman_worker'][@project='UBS:Bootstrap'][@repository='standard'][@package='kernel-ubs'][@arch='x86_64'])" \
        "$dir/container-workerstatus.xml") == 1 ]] ||
        provider_boot_die 'Podman capture does not overlap the active bootstrap assignment'
}

provider_boot_run_id() {
    jq -er '[.id, .attempt, .committed_lease_id] | map(tostring) | join(".")' "$1/job.json"
}

provider_boot_kvm() {
    local dir=$1 rpm_sha=$2 kernel=$3 initrd=$4 release=$5 mode=$6 run log final
    if [[ $mode == worker ]]; then
        run=$(provider_boot_run_id "$dir")
        log=$dir/worker.jsonl
        final=$(jq -ers --arg run "$run" --arg object "$rpm_sha" --arg kernel "$kernel" --arg initrd "$initrd" '
            [.[].fields | select(.message == "selected native KVM boot inputs" and .run == $run)]
            | select(length == 1) | .[0] | select(
                .source == "project" and .repository == "UBS:Bootstrap/standard" and .format == "RECIPE_FORMAT_RPM"
                and .target_project == "openSUSE:Leap:16.0" and .target_repository == "standard"
                and .target_arch == "x86_64" and .object == $object and .kernel == $kernel and .initrd == $initrd
                and .isa == "x86_64" and .machine == "q35" and .transport == "af-vsock-3lane-v1"
            ) | .final_initrd | strings' "$log")
    else
        log=$dir/build.log
        run=$(sed -nE 's/^local_run=([^ ]+) engine=native-Kvm .*/\1/p' "$log")
        grep -Fq 'KVM boots a guest controlled by the build project' "$log" ||
            provider_boot_die 'ubsc did not emit the expected KVM trust notice'
        final=$(sed -nE "s/^selected native KVM boot inputs: source=project repository=UBS:Bootstrap\/standard object=$rpm_sha format=RECIPE_FORMAT_RPM kernel=$kernel initrd=$initrd final_initrd=([0-9a-f]{64}) .*/\1/p" "$log")
    fi
    [[ $run =~ ^[A-Za-z0-9._-]+$ ]] || provider_boot_die 'missing unique KVM run identity'
    provider_boot_digest "$final"
    [[ $final != "$initrd" ]] || provider_boot_die 'QEMU initrd must include the guest overlay'
    # Same direct-boot argv checks as the native-kvm project-boot replay.
    python3 - "$dir" "$run" "$mode" "$kernel" "$final" <<'PY'
import pathlib
import re
import sys

directory, run, mode, kernel, final_initrd = sys.argv[1:]
directory = pathlib.Path(directory)

def require(condition, message):
    if not condition:
        sys.exit(f"provider: {message}")

argv = (directory / "qemu.cmdline").read_bytes()
require(argv.endswith(b"\0"), "QEMU cmdline must be the raw NUL-separated proc observation")
argv = argv[:-1].decode().split("\0")
require(pathlib.Path(argv[0]).name == "qemu-system-x86_64", "wrong QEMU executable")

def argument(name):
    values = [value for key, value in zip(argv, argv[1:]) if key == name]
    require(len(values) == 1, f"expected one QEMU {name}")
    return values[0]

for flag, value in {
    "-machine": "q35", "-accel": "kvm", "-cpu": "host", "-nic": "none",
    "-kernel": "/proc/self/fd/4", "-initrd": "/proc/self/fd/5",
}.items():
    require(argument(flag) == value, f"unexpected QEMU {flag}")
for arg in argv[1:]:
    flag = arg.lstrip("-").split("=", 1)[0]
    require("tcg" not in arg and "pflash" not in arg and
            not (arg.startswith("-") and (
                flag in {"bios", "pflash", "readconfig", "M", "enable-kvm", "netdev", "net"} or
                flag in {"machine", "accel", "cpu", "kernel", "initrd", "append", "nic"}
                and (arg.startswith("--") or "=" in arg)
            )), "firmware, networking, or fallback QEMU option")
cid = [value for key, value in zip(argv, argv[1:]) if key == "-device"
       and value.startswith("vhost-vsock-pci,guest-cid=")]
require(len(cid) == 1 and re.fullmatch(r"vhost-vsock-pci,guest-cid=[0-9]+", cid[0])
        and 2 < int(cid[0].split("=")[1]) < 2**32, "missing unique vsock device")
append = argument("-append").split()
for key, expected in {"rdinit": "/ubs/runner", "console": "ttyS0", "ubs.run": run}.items():
    require([token for token in append if token.startswith(key + "=")] == [f"{key}={expected}"],
            f"wrong boot argument {key}")
ports = [token.split("=", 1)[1] for token in append if token.startswith("ubs.vsock=")]
require(len(ports) == 1 and re.fullmatch(r"[0-9]+,[0-9]+,[0-9]+", ports[0]),
        "missing three vsock lanes")
ports = set(map(int, ports[0].split(",")))
require(len(ports) == 3 and all(1024 <= port < 2**32 - 1 for port in ports), "invalid vsock ports")
require([value for value in append if value.split("=", 1)[0] == "ubs.local"] ==
        (["ubs.local=build"] if mode == "local" else []), "wrong native boot mode")
for fd, expected in [(4, kernel), (5, final_initrd)]:
    require((directory / f"qemu-fd-{fd}.sha256").read_text().strip() == expected,
            f"live QEMU fd {fd} does not contain the selected boot input")
PY
    # This marker came from the running recipe, through the authenticated
    # guest log lane; the committed result/verified local RPM is separate evidence.
    grep -Fxq "qa-native-kvm: package=hello release=$release run=$run" "$dir/build.log" ||
        provider_boot_die 'guest did not report the pinned release and launch run'
}

provider_boot_hello() {
    local dir=$1 boot=$2 binary rpm_sha
    rpm_sha=$(<"$boot/rpm.sha256")
    binary=$(<"$boot/rpm-name")
    provider_boot_pin "$dir/frozen.xml" "$rpm_sha" "$binary"
    provider_boot_pin "$dir/buildinfo.xml" '' "$binary"
    provider_boot_binary "$leap_project" hello "$dir" >"$dir/rpm-name"
    provider_boot_kvm "$dir" "$rpm_sha" "$(provider_boot_member_sha "$boot" .build.kernel.kvm)" \
        "$(provider_boot_member_sha "$boot" .build.initrd.kvm)" "$(<"$boot/release")" worker
}

provider_boot_hello_probe() (
    local checkout="$work/hello-checkout" spec
    cd -- "$work"
    provider_boot_cli checkout -o "$checkout" "$leap_project/hello" >"$work/hello-checkout.log" 2>&1
    spec=$checkout/hello.spec
    [[ -f $spec && ! -L $spec &&
        $(grep -Ec '^%build([[:space:]]|$)' "$spec") == 1 ]] ||
        provider_boot_die 'locked Leap hello source must have one %build section'
    cp -- "$spec" "$work/hello-original.spec"
    awk '
        { print }
        /^%build([[:space:]]|$)/ {
            print "qa_cmdline=$(cat /proc/cmdline)"
            print "for qa_arg in $qa_cmdline; do"
            print "    case $qa_arg in ubs.run=*) qa_run=${qa_arg#ubs.run=};; esac"
            print "done"
            print "echo \"qa-native-kvm: package=hello release=$(uname -r) run=${qa_run:?missing guest run}\""
        }
    ' "$work/hello-original.spec" >"$spec"
    cp -- "$spec" "$work/hello-probed.spec"
    cd -- "$checkout"
    provider_boot_cli commit -m 'Record live guest release and run in disposable provider QA' \
        >"$work/hello-commit.log" 2>&1
)

provider_boot_phase() {
    local phase=$1 old_boot=$2 old_hello=$3 upstream=$4 digest=$5 origin=$6 dir
    dir=$work/podman-$phase
    mkdir -- "$dir"
    provider_boot_observe start "podman-$phase" "$dir"
    provider_boot_switch start podman "$podman_unit" "$podman_worker" "$kvm_worker" "$dir"
    if [[ $phase == a ]]; then
        provider_boot_hook seed "$repo_root" "$podman_pool"
        provider_boot_hello_probe
    else
        provider_boot_hook advance "$upstream" "$digest" "$origin"
    fi
    provider_boot_snapshot "$bootstrap_project" kernel-ubs "$dir" "$old_boot" "$podman_worker" podman "$podman_pool"
    provider_boot_observe stop "podman-$phase" "$dir"
    provider_boot_container "$dir"
    provider_boot_kernel "$dir" "$upstream" "$digest" "$origin"
    provider_boot_switch stop podman "$podman_unit" "$podman_worker" "$kvm_worker" "$dir"

    local hello=$work/kvm-$phase
    mkdir -- "$hello"
    # Leap's VMinstall-only dependency need not trigger a rebuild. Submit an
    # explicit request before starting the new worker, without changing isolation.
    provider_boot_api -X POST "/build/$leap_project?cmd=rebuild&repository=standard&arch=x86_64&package=hello" \
        >"$hello/rebuild.xml"
    provider_boot_observe start "kvm-$phase" "$hello"
    provider_boot_switch start kvm "$kvm_unit" "$kvm_worker" "$podman_worker" "$hello"
    provider_boot_snapshot "$leap_project" hello "$hello" "$old_hello" "$kvm_worker" kvm "$kvm_pool"
    provider_boot_observe stop "kvm-$phase" "$hello"
    provider_boot_hello "$hello" "$dir"
    provider_boot_switch stop kvm "$kvm_unit" "$kvm_worker" "$podman_worker" "$hello"
}

provider_boot_upstream() {
    local file=$1 digest=$2
    provider_boot_digest "$digest"
    [[ $file == /* && -f $file && ! -L $file && $(provider_boot_sha "$file") == "$digest" &&
        $(rpm -qp --qf '%{NAME} %{ARCH}' "$file") == 'kernel-default x86_64' ]] ||
        provider_boot_die 'reviewed upstream kernel RPM does not match its lock'
}

provider_boot_check_old() {
    local project=$1 package=$2 dir=$3 id
    id=$(jq -er .id "$dir/job.json")
    provider_boot_db "$project" "$package" "$dir/after-update.json"
    jq -Se --argjson id "$id" '.jobs[] | select(.id == $id)' "$dir/after-update.json" >"$dir/job-after-update.json"
    cmp -s -- "$dir/job.json" "$dir/job-after-update.json" ||
        provider_boot_die "$project/$package: old committed job or frozen buildinfo changed after upstream update"
}

provider_bootstrap() (
    local lab=${UBS_QA_PROVIDER_LAB:-} hook=${UBS_QA_PROVIDER_LAB:-}/bootstrap-lab
    local work=$evidence/bootstrap config ubsc oscrc api limit
    local bootstrap_project=UBS:Bootstrap leap_project=openSUSE:Leap:16.0 kvm_pool=staging-kvm
    local podman_unit kvm_unit podman_account podman_worker kvm_worker podman_pool podman_workspace podman_image
    local db_service download upstream_a upstream_b sha_a sha_b origin_a=SUSE:SLFO:1.2/standard origin_b
    local observer='' active_backend='' active_unit='' command
    provider_boot_init bootstrap
    for command in psql systemctl curl lsinitrd; do
        command -v "$command" >/dev/null || provider_boot_die "missing $command"
    done
    podman_account=$(provider_boot_get podman_account)
    podman_worker=$(provider_boot_get podman_worker)
    kvm_worker=$(provider_boot_get kvm_worker)
    podman_pool=$(provider_boot_get podman_pool)
    podman_workspace=$(provider_boot_get podman_workspace)
    podman_image=$(provider_boot_get podman_image_sha256)
    db_service=$(provider_boot_get db_service_file)
    download=$(provider_boot_get download)
    upstream_a=$(provider_boot_get upstream_a)
    upstream_b=$(provider_boot_get upstream_b)
    sha_b=$(provider_boot_get upstream_b_sha256)
    origin_b=$(provider_boot_get upstream_b_origin)
    for command in "$podman_account" "$podman_worker" "$kvm_worker" "$podman_pool"; do
        provider_boot_token "$command" 'account, worker or pool name'
    done
    [[ $podman_account =~ ^[a-z_][a-z0-9_-]*$ && $(id -u "$podman_account") != 0 &&
        $podman_worker != "$kvm_worker" && $podman_pool != "$kvm_pool" ]] ||
        provider_boot_die 'configure dedicated pools and distinct worker IDs, with a nonroot Podman account'
    [[ $db_service == /* && -f $db_service && -r $db_service &&
        $podman_workspace == /* && $download =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?/repositories/[a-zA-Z0-9/_.:-]+$ &&
        $download != */ && $origin_b =~ ^[A-Za-z0-9][A-Za-z0-9_.:-]*/[A-Za-z0-9][A-Za-z0-9_.-]*$ ]] ||
        provider_boot_die 'invalid read-only database, workspace, download or reviewed upstream location'
    provider_boot_digest "$podman_image"
    sha_a=$(awk '$1 == "SUSE:SLFO:1.2" && $2 == "kernel-default" {print $4}' \
        "$repo_root/deploy/staging/seed/base.lock")
    provider_boot_upstream "$upstream_a" "$sha_a"
    provider_boot_upstream "$upstream_b" "$sha_b"
    [[ $sha_a != "$sha_b" ]] || provider_boot_die 'new upstream kernel object is unchanged'
    podman_unit="ubs-worker-podman@$podman_account.service"
    kvm_unit=ubs-worker@staging.service
    for command in "$podman_unit" "$kvm_unit"; do
        [[ $(systemctl show --property=ActiveState --value -- "$command") == inactive &&
            $(systemctl show --property=LoadState --value -- "$command") == loaded ]] ||
            provider_boot_die 'both dedicated worker units must be installed and stopped'
    done
    provider_boot_db "$bootstrap_project" kernel-ubs "$work/bootstrap-initial.json"
    provider_boot_db "$leap_project" hello "$work/hello-initial.json"
    for command in bootstrap hello; do
        jq -e '.jobs == [] and .active == 0' "$work/$command-initial.json" >/dev/null ||
            provider_boot_die 'use a fresh disposable instance with no prior bootstrap or hello jobs'
    done
    trap provider_boot_cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    provider_boot_phase a 0 0 "$upstream_a" "$sha_a" "$origin_a"
    provider_boot_phase b "$(jq -er .id "$work/podman-a/job.json")" \
        "$(jq -er .id "$work/kvm-a/job.json")" "$upstream_b" "$sha_b" "$origin_b"
    for command in rpm-name rpm.sha256 release; do
        [[ $(<"$work/podman-a/$command") != "$(<"$work/podman-b/$command")" ]] ||
            provider_boot_die "changed upstream did not produce a distinct $command"
    done
    jq -es '.[0].srcmd5 == .[1].srcmd5 and .[0].bcnt < .[1].bcnt and
            .[1].reason == "meta change"' "$work/podman-a/job.json" "$work/podman-b/job.json" >/dev/null ||
        provider_boot_die 'new upstream input did not automatically rebuild the unchanged bootstrap recipe'
    [[ $(jq -er .srcmd5 "$work/kvm-a/job.json") == "$(jq -er .srcmd5 "$work/kvm-b/job.json")" ]] ||
        provider_boot_die 'Leap hello source changed during the upstream-only update'
    provider_boot_check_old "$bootstrap_project" kernel-ubs "$work/podman-a"
    provider_boot_check_old "$leap_project" hello "$work/kvm-a"
)

provider_boot_local_product() {
    local dir=$1 root=$2 output name sha
    output=$(sed -n 's/^Published artifacts: //p' "$dir/build.log")
    [[ -n $output && $output != *$'\n'* && -d $output &&
        $(realpath -- "$output") == "$root/"* ]] ||
        provider_boot_die 'ubsc did not publish verified artifacts under the fresh build root'
    mkdir -- "$dir/artifacts"
    local -a products=("$output"/hello-[0-9]*.x86_64.rpm)
    for name in "${products[@]}"; do
        [[ -s $name && -f $name && ! -L $name &&
            $(rpm -qp --qf '%{NAME} %{ARCH}' "$name") == 'hello x86_64' ]] ||
            provider_boot_die 'local build lacks its hello x86_64 binary RPM'
        sha=$(provider_boot_sha "$name")
        awk -F'\t' -v name="${name##*/}" -v sha="$sha" \
            '$1 == name && $4 == "SHA-256 " sha { found = 1 } END { exit !found }' "$dir/build.log" ||
            provider_boot_die 'local RPM does not match ubsc verified artifact output'
        cp -- "$name" "$dir/artifacts/"
    done
}

provider_boot_local_run() (
    local dir=$1 project=$2 root=$3
    shift 3
    printf '%s\n' "$root" >"$dir/root-path"
    cd -- "$dir"
    provider_boot_cli checkout -o "$dir/checkout" "$project/hello" >"$dir/checkout.log" 2>&1 ||
        provider_boot_die 'ubsc could not check out the configured hello package'
    cd -- "$dir/checkout"
    provider_boot_cli build --clean --root "$root" "$@" standard x86_64 </dev/null >"$dir/build.log" 2>&1 ||
        provider_boot_die 'ubsc build failed; inspect the private build.log'
    jq -e --arg root "$root" --arg project "$project" \
        '.root == $root and .project == $project and .repo == "standard" and
         .arch == "x86_64" and .package == "hello"' "$root/_ubs_native_root_v1" >/dev/null ||
        provider_boot_die 'ubsc did not register the expected fresh native root'
    jq '{root, project, repo, arch, package, backend, profile}' "$root/_ubs_native_root_v1" >"$dir/root.json"
    provider_boot_local_product "$dir" "$root"
)

provider_local() (
    local lab=${UBS_QA_PROVIDER_LAB:-} hook=${UBS_QA_PROVIDER_LAB:-}/bootstrap-lab
    local work=$evidence/local config ubsc oscrc api limit
    local observer='' active_backend='' active_unit='' leap_project=openSUSE:Leap:16.0
    local container_project boot_file boot_name boot_sha release podroot kvmroot dir path kernel initrd
    provider_boot_init local
    command -v lsinitrd >/dev/null || provider_boot_die 'missing lsinitrd'
    container_project=$(provider_boot_get container_project)
    provider_boot_token "$container_project" 'container project'
    [[ $container_project == ubs-qa-* ]] || provider_boot_die 'default CLI build needs a dedicated ubs-qa-* container project'
    [[ ${UBS_LOCAL_PODMAN_ROOTS:-} == /* && -d $UBS_LOCAL_PODMAN_ROOTS &&
        -n ${UBS_LOCAL_PODMAN_IMAGE:-} && -n ${UBS_LOCAL_PODMAN_RUNNER_SHA256:-} ]] ||
        provider_boot_die 'configure the local rootless Podman mount, preloaded image and runner SHA'
    provider_boot_digest "$UBS_LOCAL_PODMAN_RUNNER_SHA256"
    boot_file=$(provider_boot_get boot_rpm)
    boot_sha=$(provider_boot_get boot_sha256)
    release=$(provider_boot_get release)
    provider_boot_digest "$boot_sha"
    provider_boot_token "$release" 'boot release'
    boot_name=${boot_file##*/}
    [[ $boot_file == /* && -f $boot_file && ! -L $boot_file &&
        $boot_name =~ ^kernel-ubs-[A-Za-z0-9_.+~^-]+\.x86_64\.rpm$ &&
        $(provider_boot_sha "$boot_file") == "$boot_sha" ]] ||
        provider_boot_die 'local KVM requires the checked, source-built bootstrap RPM'
    dir=$work/boot
    mkdir -- "$dir"
    path="/build/UBS:Bootstrap/standard/x86_64/kernel-ubs/$boot_name"
    provider_boot_api "$path" >"$dir/$boot_name"
    cmp -s -- "$boot_file" "$dir/$boot_name" ||
        provider_boot_die 'local boot RPM lock differs from the current published artifact'
    bash "$repo_root/crates/ubs-qa/e2e/native-kvm.sh" kernel-inventory \
        "$dir" "$dir/$boot_name" "$api$path" "$boot_sha"
    kernel=$(provider_boot_member_sha "$dir" .build.kernel.kvm)
    initrd=$(provider_boot_member_sha "$dir" .build.initrd.kvm)
    provider_boot_api '/build/openSUSE:Leap:16.0/standard/x86_64/hello/_buildinfo' >"$dir/buildinfo.xml"
    provider_boot_pin "$dir/buildinfo.xml" '' "$boot_name"
    provider_boot_api "/ubs/v1/projects/$container_project/packages/hello/build-isolation" >"$work/container-policy.json"
    jq -e '.isolation_policy == "any"' "$work/container-policy.json" >/dev/null ||
        provider_boot_die 'default CLI case needs effective isolation any'
    provider_boot_api "/ubs/v1/projects/$leap_project/packages/hello/build-isolation" >"$work/kvm-policy.json"
    jq -e '.isolation_policy == "kvm"' "$work/kvm-policy.json" >/dev/null ||
        provider_boot_die 'explicit CLI KVM case needs effective isolation kvm'
    podroot=$(mktemp -d -- "$(realpath "$UBS_LOCAL_PODMAN_ROOTS")/provider-qa.XXXXXXXX")
    kvmroot=$(mktemp -d -- "$work/kvm-root.XXXXXXXX")
    trap provider_boot_cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkdir -- "$work/default" "$work/local-kvm"
    provider_boot_local_run "$work/default" "$container_project" "$podroot"
    if ! jq -e '.backend == "podman" and (.profile | test("^podman:[a-f0-9]{64}$"))' \
        "$work/default/root.json" >/dev/null ||
        ! grep -Eq '^local_run=[^ ]+ engine=native-Container ' "$work/default/build.log"; then
        provider_boot_die 'unqualified ubsc build did not use the container backend'
    fi
    provider_boot_observe start local-kvm "$work/local-kvm"
    provider_boot_local_run "$work/local-kvm" "$leap_project" "$kvmroot" --backend kvm
    provider_boot_observe stop local-kvm "$work/local-kvm"
    jq -e --arg profile "kvm:$boot_sha" '.backend == "kvm" and .profile == $profile' \
        "$work/local-kvm/root.json" >/dev/null ||
        provider_boot_die 'explicit ubsc KVM root differs from the frozen project RPM'
    provider_boot_kvm "$work/local-kvm" "$boot_sha" "$kernel" "$initrd" "$release" local
)
