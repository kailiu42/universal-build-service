# Deploy a UBS worker

For a dedicated Kubernetes cluster, use the [standalone Pod worker](#standalone-kubernetes-pod-worker).
For a dedicated Linux host, use the systemd deployments below.

## Standalone Kubernetes Pod worker

The [Pod worker values example](../helm/ubs/values-pod-worker.example.yaml)
installs only the worker; connect it to an existing UBS control plane.
Run the following from the repository root against the target cluster:

1. Copy the values. Replace the example registry and digest, gateway and OIDC
   settings, storage IP and hostname, and pool and node settings. Use the
   [runtime and networking prerequisites](../helm/ubs/docs/k3s-pod-worker.md#prerequisites)
   to prepare Kubernetes 1.36+ for userns or Kata before routing builds to it.

   ```sh
   cp deploy/helm/ubs/values-pod-worker.example.yaml ./pod-worker-values.yaml
   ```

2. Prepare the separate namespaces and create the referenced OIDC Secret in
   `ubs-worker` from a local credential file. If required, provision the
   gateway mTLS Secret and the private CA ConfigMap there too, using the keys
   documented in the values. Keep credential data out of Helm values. Adjust
   these commands if you changed the namespace or Secret names. Apply the
   build namespace label when Pod Security Admission is enabled.

   ```sh
   kubectl create namespace ubs-worker
   kubectl create namespace ubs-builds
   kubectl label namespace ubs-builds pod-security.kubernetes.io/enforce=privileged
   kubectl -n ubs-worker create secret generic example-pod-worker-oidc \
     --from-file=client-secret=/path/to/worker-client-secret
   ```

3. Install the worker using only the copied values. Before dispatching builds,
   [configure the dispatcher pool and verify the cluster](../helm/ubs/docs/k3s-pod-worker.md#route-builds-to-the-pool).

   ```sh
   helm upgrade --install ubs-pod deploy/helm/ubs --namespace ubs-worker \
     --values ./pod-worker-values.yaml --wait --timeout 5m
   ```

## Systemd workers

Use a dedicated Linux build host. The package KVM systemd examples run as root;
the [rootless Podman worker](#rootless-podman-rpm-worker) uses a dedicated
nonroot account. For official Linux packages, follow the
[release verification and installation guide](../release/README.md) before
installing the worker. On x86-64, systemd package workers use native KVM
for RPM, Debian, Arch, and Alpine builds. On AArch64, native package KVM
supports RPM only. The [Pod worker](../helm/ubs/docs/k3s-pod-worker.md)
remains a separate route.
[Yocto workers](#yocto-workers-kvm-or-rootless-podman) use a dedicated pool
and cannot serve package builds.

Provide a WorkerGateway URL, an OIDC client with the worker audience and
role, a distinct stable worker ID, and the HTTPS origins serving source
inputs, binary inputs and result uploads. Keep worker credentials separate
from API credentials.
For this deployment the worker only connects outbound on TCP 443 (plus
DNS); it does not accept inbound build traffic. A Gateway or Ingress
fronting storage must support **8 MiB PATCH request bodies** and
**long-running GET requests**. The WorkerGateway needs long-lived gRPC
streams over HTTP/2.

## Size settings and migration

Worker YAML sizes are strings with a positive decimal integer followed
immediately by a case-sensitive unit: `B`, `K`/`Ki`/`KiB`, `M`/`Mi`/`MiB`,
`G`/`Gi`/`GiB`, or `T`/`Ti`/`TiB`. Every step multiplies by 1024, so `2G`,
`2Gi`, and `2GiB` mean the same size. For these settings, naked numbers
(even quoted), zero, signs, fractions, whitespace, and units such as `MB`
or `GB` are invalid.

Migrate explicit settings as follows. Defaults are unchanged; keep omitted
settings omitted unless you intend to override them.

| Setting | Before | After | What it controls |
| --- | --- | --- | --- |
| `capacity` | `memory: 8192` | `memory: 8GiB` | Total worker build memory budget |
| `capacity` | `disk: 65536` | `disk: 64GiB` | Total worker build disk budget |
| `provider.kvm.vm` | `memory: 2048` | `memory: 2GiB` | Static guest RAM |
| `provider.kvm.vm` | `disk: 16384` | `disk: 16GiB` | Static guest disk size |
| `provider.kvm.vm` | `overhead: 512` | `overhead: 512MiB` | Host memory reserved per KVM build |
| `provider.kvm.budget` | `input_mib: 4096` | `input: 4GiB` | Staging, input disk, and temporary boot files |
| `provider.kvm.budget` | `output_mib: 2048` | `output: 2GiB` | Limit for returned package files |
| `provider.kvm.budget` | `filesystem_mib: 1024` | `filesystem: 1GiB` | Log, staging metadata, and filesystem allowance |
| `provider.kvm.budget` | `guest_reserved_mib: 512` | `guest_reserved: 512MiB` | Guest system RAM in addition to VM overhead |
| `provider.kubernetes` | `disk_overhead_mib: 512` | `disk_overhead: 512MiB` | Per-build ephemeral storage overhead, separate from the build disk |
| `workloads.yocto` | `disk_reserve_bytes: 8589934592` | `disk_reserve: 8GiB` | Free disk space to leave for Yocto |
| `cache` | `size: 10737418240` | `size: 10GiB` | Shared binary cache limit |
| `build` | `logsizelimit: 500000000` | `logsizelimit: 500000000B` | Maximum build log size |

The old keys are rejected, so replace them rather than adding the new keys
alongside them. Only `workloads.yocto.disk_reserve`, `cache.size`, and
`build.logsizelimit` accept any positive byte count. All the other sizes in
the table must be exact multiples of `1MiB`: `1024KiB` works, but `1025KiB`
does not, and nothing is rounded. Every size must fit in an unsigned
64-bit byte count. `provider.kvm.vm` and `provider.kvm.budget` sizes are additionally
limited to 4,294,967,295 MiB each. Kubernetes disk overhead plus native Pod
disk overhead must be below the signed 64-bit byte limit. Backend checks
still apply, including the native KVM filesystem headroom requirement and
capacity checks at startup. Counts, percentages, and other settings not
listed in the table keep their existing syntax.

Before restarting systemd, validate each updated file with the binary that
will run it. Replace `/usr/bin/ubs-worker` with the path to the new binary
if it has not been installed yet:

```sh
sudo /usr/bin/ubs-worker config validate --config /etc/ubs/worker.yaml
```

For a template unit, use `/etc/ubs/worker-<instance>.yaml` instead. Fix any
errors before restarting. Validation is local and does not check gateway
connectivity or guarantee that the host can satisfy the configured budget.

## Execution provider policy

Set Resource Policy's `execution_provider` to `kvm`, `podman`,
`k8s-userns`, or `k8s-kata` to require that provider. The package setting
overrides the project setting; if neither is set, `auto` allows any
otherwise eligible provider. Route workloads to approved pools even
when using `auto`. See [worker pool routing](../helm/ubs/README.md#build-workers).
If no worker matches the effective policy, jobs stay `scheduled` with a
`details` message rather than falling back to a different provider.

See [building the project kernel package](kernel-ubs/README.md) for
the RFC-0010 source recipes. Bootstrap them in container/chroot builds
before configuring KVM consumers; importing a recipe does not enable
additional worker formats.

## Recipe checks

Builds leave recipe tests to the tool by default. The worker honors the
check policy frozen in the assignment; it does not change post-build validation.
See the [worker protocol](../../crates/ubs-proto/proto/ubs/worker/v1/README.md#recipe-check-policy).

## Rootless Podman RPM worker

RFC-0011 profile E is an opt-in container provider. This section uses a
dedicated pool for native `x86_64` RPM builds, including VM-free
bootstrap builds. It matches `podman` and `auto`, not `kvm` or either
Kubernetes provider policy. Leave existing KVM and Kubernetes deployments
unchanged. For a separate
Yocto pool, see [Rootless Podman Yocto workers](#rootless-podman-yocto-workers).

### Qualify the host

- Use a dedicated physical `x86_64` Linux build host. Provision a dedicated
  nonroot service account and group named for the unit instance, with a
  stable UID/GID and no interactive access or elevated worker privileges.
  Install the supported rootless Podman runtime and its host-provided
  `newuidmap` and `newgidmap` helpers. Give the account nonoverlapping
  `/etc/subuid` and `/etc/subgid` ranges sufficient for the configured
  `userns_size` for every configured slot at once. Do not share the
  account or its Podman stores with another service. At startup the worker
  resolves each configured `linux/amd64` image through the account's
  rootless Podman, pulling it if absent. The worker retains the immutable
  image ID for the session and withholds offers for images it cannot qualify.
- Use normal Podman registry authentication for private images. Keep registry
  and other host credentials out of build containers, including any mounts
  supplied by the host's Podman configuration.
- Use a unified cgroup v2 hierarchy with the `cpu`, `memory` and `pids`
  controllers delegated to the service, and a systemd version that
  supports `DelegateSubgroup=`. Let systemd and Podman manage the cgroup
  hierarchy; the worker does not move its own processes. Do not impose
  `NoNewPrivileges=yes` on the **outer service**: it would prevent the
  setuid mapping helpers from installing subordinate ID maps. The
  isolated build runner still runs with no-new-privileges. Do not grant
  the daemon capabilities or run it as root to work around mapping or
  delegation failures.
- Use a local ext4, XFS or btrfs filesystem for `build.root_dir`. Keep it
  private and writable by the service account. The worker manages private
  `build.root_dir/podman/<slot>` workspaces. Worker-owned results and
  control files are outside the directories mounted into the container.
  Do not mount another filesystem inside the slot
  workspace tree. Keep the Podman image store and `cache.dir` (downloaded
  binaries) private and outside that tree.
- Builds use automatic user namespaces, `--network=none`, a seccomp
  profile and read-only input mounts. Do not expose writable shared
  caches, service credentials, or the Podman runtime/socket to builds.

### Configure and qualify the worker

Use the [Podman worker example](worker-podman.example.yaml). Install the
configuration under `/etc/ubs`, administrator-owned and not writable by the
worker. Set `workloads.package.images.rpm` to the approved image name.
Replace the example endpoints, worker ID and pool with approved values.
Install a worker-role OIDC client credential readable only by the service
account, and allow only the actual HTTPS storage origins. Do not put
credentials in the configuration or shell environment.

Set `provider.kind: podman` and `workloads.package.formats: [rpm]`.
The only setting under `provider.podman` is the numeric `userns_size`.
Set the build path with `build.root_dir`, and see
[Disk budget and pressure](#disk-budget-and-pressure) for capacity settings.

Install [`ubs-worker-podman@.service`](ubs-worker-podman@.service) and use
`ubs-worker-podman@<account>.service` with
`/etc/ubs/worker-<account>.yaml`. The unit validates the file before starting
the daemon. With `Delegate=yes` and `DelegateSubgroup=supervisor`, systemd
places the worker in a subgroup, leaving the delegated parent free of worker
processes. The worker configures Podman to use `cgroupfs`, so it doesn't need
a user session D-Bus socket. To run the worker directly
with `ubs-worker run --config /path/to/worker.yaml`, use the dedicated
account in a systemd session or unit where rootless Podman can apply CPU,
memory and PID limits. Set `HOME` and `XDG_RUNTIME_DIR` to private
directories owned by that account.

Configuration validation is not host qualification. At startup the worker
checks that `podman info` succeeds and resolves images, but does not launch
test containers. Run real builds to verify the runner, user namespace and
resource limits before routing production builds. If these checks fail,
keep the pool out of service; do not weaken isolation or fall back to
another runtime.

RPM projects must include the distribution's `rpm` and its runtime
libraries in `Preinstall`. Dependency installation and `rpmbuild`
then use the distribution's RPM database in the buildroot.

CI runs Leap and openEuler SP5 builds through the worker's rootless
Podman provider. On a qualified x86-64 host with the image loaded in Docker,
reproduce them from the checkout used to build the image:
`bash .github/scripts/worker-podman-smoke.sh ubs-worker:smoke`.
These smoke tests do not replace qualification of the deployment host.

Have the platform administrator follow
the [revision-6 rollout procedure](../helm/ubs/README.md#cut-over-execution-provider-policy-and-workergateway-to-revision-6)
when replacing older workers. Verify that the worker advertises the
intended distinct pool and `x86_64` Podman container offers, and confirm
a matching resource grant, accepted registration and a live session
(`/readyz`). Requalify changes to the host, image, or offer before
returning the worker to service. Set `execution_provider` to
`podman` **and** set `worker_pool` to that pool only for the intended
bootstrap projects or packages. Check the effective package policy
before submitting work.
Do not enable this unit by default or repoint existing VM workloads.
For an end-to-end check, see the
[Staging bootstrap and KVM boot procedure](../staging/README.md#bootstrap-staging-with-rootless-podman).

### Disk budget and pressure

The worker advertises a single `Fixed` disk class of
`floor(disk budget in bytes / worker.slots)` per slot. Set
`capacity.disk` to pin the total budget. It cannot exceed the nominal
size of the `build.root_dir` filesystem minus the Yocto `disk_reserve`
(when applicable). If omitted, the budget is `floor((nominal bytes
minus that reserve) * provider.disk_high_percent / 100)`: by default
85% of the nominal size after reserve. A filesystem resize or change to
the high watermark can change the inferred budget at startup.

Running grants consume this logical budget. Changes in free space and
estimated cache growth do not resize the budget or the fixed disk class.
Filesystem pressure pauses new admissions separately.

The worker monitors its build filesystem. It pauses new builds when
space or inode usage reaches `provider.disk_high_percent` (default 85),
or when disk sampling fails. Admission resumes only when all monitored
usage is at or below `provider.disk_low_percent` (default 75). Inode
watermarks apply to filesystems reporting an inode pool. Set both
thresholds so `0 < disk_low_percent < disk_high_percent < 100`.
Watch `ubs_worker_disk_available_bytes`, `ubs_worker_disk_pressure_paused`
and `ubs_worker_disk_sample_errors_total` on `/metrics`.

There are no per-job disk limits. The disk grant is scheduling accounting,
not a reservation or write limit. Watermarks do not stop existing
writers: one build or another host process can fill the shared filesystem.
Budget space and inodes for concurrent builds and other users of the
filesystem, including image storage or caches on the same filesystem.

### Upgrade an existing Podman worker

Stop new dispatch, drain or fence outstanding attempts, stop the old
unit and confirm the old worker is unregistered. Rebuild and publish the
package or Yocto executor images from the upgraded release. Set their
references in `workloads.package.images` or `workloads.yocto.executors`,
respectively.
Move the remaining Yocto settings into `workloads.yocto` and remove the old
`profile` key. Do not run an upgraded worker with old executor images.

Replace the binary and unit, remove every old `provider.podman` key
except `userns_size`, and remove the old privileged unit hooks. Remove local
overrides that conflict with `Delegate=yes` or `DelegateSubgroup=supervisor`
in the shipped template. Use a clean `build.root_dir` workspace. Run
`systemctl daemon-reload` and validate the updated YAML before starting the
instance again. Check `systemctl status ubs-worker-podman@<account>.service`
to confirm the worker is in `supervisor`. Requalify the images, host and
offers, and verify registration and `/readyz` before resuming dispatch.

### Qualify additional package formats

Keep a separate evidence record for each image digest, format and slot
geometry. For each format this pool is intended to serve, add it to
`workloads.package.formats` and set its image reference in
`workloads.package.images`:

| Format | Required recipe | Offline install check |
| --- | --- | --- |
| `rpm` | `.spec` | `rpm` in a clean RPM root |
| `deb` | `.dsc` | `dpkg` in a clean Debian root |
| `arch` | `PKGBUILD` | `pacman` in a clean Arch root |
| `apk` | `APKBUILD` | `apk` in a clean Alpine root |

Use frozen dependencies and verify real offline builds and installs in
disposable roots. Record the runner, image digest, offered formats, package
metadata, file ownership, xattrs and Arch file capabilities. On a
disposable build filesystem, drive space usage, then inode usage where
supported, to the high watermark while another build runs. Confirm that
new work pauses without interrupting the running build, and that it
stays paused until usage falls to or below the low watermark. With two
slots active, verify neither can access the other's files. Also verify
rejection of `kvm`, `k8s-userns`, `k8s-kata`, PESIGN and a mismatched disk
grant. Verify that cancelling or fencing a job removes its processes and mounts without
publishing, and that its slot can be reused. Keep formats without
matching evidence disabled, even if another format qualifies.

To retire the pool, stop new dispatch to it, drain or fence outstanding
attempts, then stop the worker and remove its credentials from the host
before reassigning it. Restore
only previously approved routing and keep jobs scheduled if no certified
worker fits their policy.

## Yocto workers: KVM or rootless Podman

Use a dedicated Yocto pool. The provider must satisfy the build's effective
execution provider policy; moving a build between pools does not change it.

### Yocto KVM workers

Use a dedicated worker pool and an unprivileged service account. Delegate the
cgroup v2 `cpu`, `memory`, and `pids` controllers (`Delegate=yes`). Select
`provider.kind: kvm` for builds routed to native KVM.
Yocto KVM uses `/usr/bin/qemu-system-x86_64`, `mke2fs`, and `fallocate`.
Give the service account access to `/dev/kvm` and `/dev/vhost-vsock` and
enable unprivileged user namespaces for virtiofsd. Use a virtiofsd build that
supports `--translate-uid` and `--translate-gid`; set
`workloads.yocto.virtiofsd` if its path differs from `/usr/libexec/virtiofsd`.

Install the `manifest.json`, kernel, initramfs, and `rootfs.ext4` produced by
`images/yocto-executor/build.sh` together in a trusted release directory.
Make the directory writable only by the administrator or the worker. To
upgrade, install a new directory and restart the service; never overwrite
the live artifacts in place. Set the digest to the manifest's `oci.digest`.
The daemon verifies each guest file against that manifest before accepting
work and keeps the verified files open. It does not fall back to another provider.

Configure a Yocto workload instead of a package workload:

```yaml
provider:
  kind: kvm
  kvm:
    vm: {}
    budget: {}
workloads:
  yocto:
    workspace_dir: /srv/ubs/yocto-work
    cache_dir: /srv/ubs/yocto-cache
    disk_reserve: 8GiB
    trusted_origins: [https://source.example.net]
    cachestore_url: https://cache.example.net
    # cachestore_ca_file: /etc/ubs/ca/cache.crt
    executors:
      scarthgap:
        manifest: /srv/ubs/executors/scarthgap/manifest.json
        digest: 'sha256:<local OCI manifest digest>'
```

The worker advertises `yocto` after preflight; do not add it to
`worker.capabilities`. The source shard
origins use the existing `storage` TLS settings and the cachestore has its
own trust roots.

Create the cache and workspace directories with mode `0700` on the same local
ext4 or XFS NVMe filesystem, separate from `build.root_dir`. Each attempt gets
a private writable workspace; it cannot write the shared trees or download
mirror. Reserve free space and inodes with `disk_reserve` and
`min_free_inodes` under `workloads.yocto`. Tune `capacity` for the local disk
and memory budget; when the dispatcher omits a grant, each slot uses its
share of that budget.
KVM uses the grant for vCPUs, CPU quota, guest RAM, and disk. It reserves
additional host memory for QEMU and virtiofsd; the disk grant covers both
the disposable ext4 job disk and staging on the host. Planning and building
guests have no NIC.

### Rootless Podman Yocto workers

Requalify existing Podman Yocto pools before reopening them. Use the
[same profile E host qualification](#qualify-the-host) and
[systemd unit](#configure-and-qualify-the-worker) as the RPM pool, but a
different local service account, worker ID, pool and `build.root_dir`. Set
`provider.kind: podman` and set `provider.podman.userns_size` for this
worker. Follow the [upgrade procedure](#upgrade-an-existing-podman-worker)
and [disk budget guidance](#disk-budget-and-pressure).
Configure only `workloads.yocto`, not `workloads.package`. Keep the worker-owned Yocto
workspace and cache separate from each other and from `build.root_dir`.
Writable container build data belongs under the worker's private Podman
slot workspace; do not mount host caches writable.

Under `workloads.yocto`, keep `disk_reserve`, `trusted_origins` and
`cachestore_url`. For each intended release, configure only the approved
image reference in its executor entry:

```yaml
executors:
  scarthgap:
    image: registry.example.invalid/ubs/yocto-scarthgap:example
```

Replace the example image name. The worker advertises the resolved image's
OCI manifest digest, or `sha256:<image ID>` when a local image has no manifest
digest. It accepts only tasks frozen to that advertised identity and launches
the immutable local image ID resolved at startup. Enable only releases that
pass live qualification and independent review. Confirm a matching grant and
successful Yocto build on this separate pool before returning it to
service. Route only jobs whose approved policy admits `podman` and
selects this pool. If qualification fails, keep the
pool closed; do not weaken a policy or reuse the RPM pool.

### Restricted source networks

Configure `workloads.yocto.source_networks` by write-domain ID and zero-based
worker slot. Only `resolve` and `fetch` use these attachments. Planning
(including signature review), building, and all Package work remain offline.
An online stage cannot start if its exact domain and slot have no usable
attachment; it never falls back to the host or default network.

For KVM, provision a TAP dedicated to the configured slot and domain. Give the
worker account access to that TAP, and install a Scarthgap guest bundle that
supports static source networking. Example entry:

```yaml
source_networks:
  12:
    0:
      provider: kvm
      tap: ubs-y12-s0
      address: 192.0.2.10
      prefix: 24
      gateway: 192.0.2.1
      dns: 192.0.2.53
```

For rootless Podman, create the restricted named network under the worker
account. The entry uses `provider: podman`, `network`, and `dns`. A network name
is not an access policy. Enforce a default-deny policy outside the executor:
allow only authorized HTTPS source endpoints and controlled DNS, and deny the
host, other jobs, metadata, storage, and control plane. Use a dedicated HTTPS
mirror if a shared upstream IP cannot be isolated. `trusted_origins` applies
to the worker's storage client; it is not a recipe egress allowlist.

Optional `workloads.yocto.source_credentials` maps a write-domain ID to an
absolute, private source-credential manifest on the worker. The file is a
JSON array of `host`, `port`, `path_prefix`, and `authorization` grants.
Restrict it to mode `0600` and the worker account; provision and rotate it
outside the repository. Only the matching `resolve` or `fetch` attempt is
given a read-only copy. Keep source secrets out of recipe URLs and logs.

## Native package KVM worker

Select the KVM provider and the package workload. The worker does not need
obs-build:

```yaml
build:
  root_dir: /var/lib/ubs-worker/roots
provider:
  kind: kvm
  kvm:
    vm: {}
    budget: {}
workloads:
  package:
    formats: [rpm]
```

KVM uses the project's frozen boot inputs; do not configure local images or
boot paths. To opt into additional formats on x86-64,
add them to `formats`. AArch64 workers must use `rpm` only. After KVM host
preflight, the worker advertises
typed RPM (`.spec`), Debian (`.dsc`), Arch (`PKGBUILD`) or Alpine (`APKBUILD`)
offers for the enabled formats. `worker.capabilities` contains only
deployment-authorized policy labels, never workload routing.

These are native builds, not cross builds. Every KVM package job needs a
resource grant and a matching project recipe and repository configuration;
Alpine requires `Type: apk`, `Binarytype: apk`, and `Repotype: apk`. The
Worker and dispatcher both require revision 6. PESIGN and project
certificate/key recipe directives remain RPM-only on the native KVM route.

For each attempt, the worker selects `kernel-ubs` from the project's
frozen `VMinstall` inputs. The published package must match the recipe
format and native architecture and contain the kernel and raw initrd as
root-level regular `.build.kernel.kvm` and `.build.initrd.kvm` files. The
raw initrd must already contain the required early boot tools and their
loader, libraries, and configuration; the worker no longer imports a
tool closure from other packages. The worker appends its embedded
native-architecture guest agent as `/ubs/runner`. It does not read host boot
files or retry with another boot chain.

With the current dispatcher, jobs without frozen bootstrap evidence stay
scheduled. If an assignment reaches the worker but its verified package
cannot supply usable boot material, the attempt fails as `ProjectBoot`;
storage or host faults and cancellation are handled separately. Before
upgrading a pool, verify the complete replacement boot package through
the consumer repository's path. The
[Leap 16 initrd inspection](leap-16-stock-initrd.md) documents why the
inspected stock RPM is not sufficient. The
[native KVM acceptance fixture](../../crates/ubs-worker/tests/native_kvm.rs)
validates a project boot RPM on a disposable host.

The `selected native KVM boot inputs` event (`stage=Select`) records
`run`, `target_project`, `target_repository`, and `target_arch`. The
separate `repository` field identifies the boot package's source, not
necessarily the build target. Other fields are `source`, `format` (the
builder `RecipeFormat` enum name), `object` (the exact boot package
SHA-256), `isa`, `machine`, `transport`, and `protocol_minor`.
`kernel`, `initrd`, `overlay`, `final_initrd`, `profile`, and `agent` give
the SHA-256 of the kernel, raw initrd,
generated overlay, final initrd passed to QEMU, trusted profile, agent
binary, respectively. Compare the `object` digest with the local build to
confirm that both selected the same project package; their embedded agents
and final initrds can differ.
Selection evidence records host-verified inputs; it does not establish a
successful launch, guest handshake, or build.
On failure, the worker records the attempt and, when known, the target,
boot phase, and authority (for example, `project` versus `storage`).

* The host needs QEMU, accessible `/dev/kvm` and `/dev/vhost-vsock`, and
  delegated cgroup v2 `cpu` and `memory` controllers (`Delegate=yes` with
  systemd). The device permissions must allow the unprivileged QEMU process,
  including when the worker itself runs as root.
* Default native budgets are `input: 4GiB`, `output: 2GiB`,
  `filesystem: 1GiB`, `guest_reserved: 512MiB`, and
  `max_output_files: 4096`. The input budget covers both staging and the
  immutable object disk as well as temporary boot files. These defaults
  reserve `7168 MiB` of disk per concurrent slot
  (`input + output + filesystem`),
  separate from recipe usable disk, and require at least `1 MiB` of
  remaining `filesystem` headroom after deducting `build.logsizelimit`,
  `4096 B` per output file, and `2 MiB` metadata. Tune budgets upward for
  extra-large packages (such as `kernel`) based on measured peak usage,
  for example `input: 8GiB`, `output: 8GiB`, `filesystem: 2GiB`,
  and `guest_reserved: 1GiB`.

## Project signing certificate in KVM builds

A recipe can request the effective project signing certificate with a
standalone `# needssslcertforbuild` or `Obs: needssslcertforbuild` line.
The worker fetches it from the dispatcher for that build attempt and makes
the public PEM available as `_projectcert.crt` in the build's source
directory for native KVM builds. Kubernetes builds
do not support this directive. The file is not part of the stored source
snapshot; recipes that request it must not supply a source of the same name.

Upgrade the dispatcher before enabling the directive on upgraded workers.
For native KVM, the guest agent must support the injected file; the worker
ships a matching embedded agent. Ordinary builds not using the directive
do not call the certificate RPC.
If a requesting build fails, check for dispatcher support and that the
effective project signing key has a current, valid certificate. The build
log reports certificate failures without printing the PEM.

## Native KVM PESIGN

Native RPM/KVM workers can run both rounds of the Leap PESIGN flow.
Upgrade the dispatcher and workers before enabling PESIGN for the project
or package. Set `workloads.package.pesign: true` only in the authorized
RPM/KVM pool; the default is off. Each round independently uses its own frozen
project boot inputs under its own lease. The worker checks the required
PESIGN feature over the authenticated vsock session before starting that
round. It does not boot a guest at startup to decide whether to advertise
PESIGN or retry with another boot chain.

In the first build, request the project certificate and install the
distribution's `pesign-obs-integration` and its dependencies in the
resolved build root. The `brp-99-pesign` hook produces
`pesign-repackage.spec`, `pesign-repackage.changes` and the `.cpio.rsasign`
request. The OBS signer runs outside the worker. For the follow-up, the
dispatcher supplies the BRP recipe, the original RPMs and the matched
request and signature archives under a new lease. The embedded certificate
must match the public certificate for that lease. The follow-up publishes
only the final RPM set and result metadata, preserving source and exempt
RPMs byte for byte. Do not install signing credentials on workers.

Size each slot for the larger round:

* `input` covers the staged inputs, immutable guest input disk, and
  temporary boot files at their combined peak. Include the frozen boot
  RPMs and tools, build-root dependencies, configuration and sources.
  In the follow-up, also include every first-round RPM and both archives.
* `output` and `max_output_files` must cover all exported RPMs and,
  in the first round, the BRP files. `filesystem` provides separate
  space for logfile, staging metadata and filesystem overhead.
* The job's disk grant must fit the installed root, build tree and
  outputs. Allow space for expanded payloads in the follow-up,
  even when its input RPMs are small. Add `input + output + filesystem`
  to the disk grant for worker admission, and leave room
  for the cache and host overhead. Add guest system memory, VM overhead,
  and project boot preparation memory to the recipe memory grant as
  described under [build capacity](#build-capacity-and-cgroup-delegation).
  Budget for every concurrent slot.

### Run the two-stage acceptance test

Use a disposable Linux x86-64 KVM host with QEMU, `/dev/kvm` and
`/dev/vhost-vsock` accessible to QEMU, and a dedicated writable cgroup v2
directory with `cpu` and `memory` enabled in its `cgroup.subtree_control`.
The test launches each daemon in a separate child of that directory.
Install the workspace's Rust toolchain and `protoc`, and make static
linking available for the embedded guest agent. On the host install RPM
tools (`rpm`, `rpm2cpio`), GNU cpio, OpenSSL, Perl, xz, and `sbverify`
from sbsigntools. Allow at least 5 GiB of available RAM and 16 GiB of free
temporary storage, apart from workspace build artifacts. The test uses
one slot at a time with 2 GiB of recipe RAM, 4 GiB of recipe disk, 4 GiB
of input allowance, and 128 MiB for artifacts. It needs no obs-build
executable, host boot files, prebuilt fixture RPMs or presigned archives.

Prepare the fixture directory:

```text
project-cert.pem           Public PEM for the isolated test OBS signer
modsign-verify             Unmodified script from pesign-obs-integration c99462c
stage1-buildinfo.xml       Expanded Leap 16.0 RPM resolution for the fixture spec
stage1-native_boot.sha256  SHA-256 pins for Stage1's tagged boot inputs
stage2-buildinfo.xml       Expanded Leap 16.0 RPM resolution for repackaging
stage2-native_boot.sha256  SHA-256 pins for Stage2's tagged boot inputs
rpms/<bdep binary>         Exact resolved RPMs from both resolutions
```

Use the [fixture spec and sources](../../crates/ubs-qa/fixtures/pesign)
included from the checkout. Start with an OBS `_buildinfo` resolution for
`ubs-pesign-fixture` on `x86_64`. Preserve the project/repository, expanded
RPM configuration and full dependency closure, including the ordered
`bdep` entries, preinstall/vminstall/runscripts flags and `hdrmd5` pins.
Each `bdep` needs `name`, `project`, `repository`, `repoarch`, `package`
and `binary` (the RPM basename). The test sets the recipe filenames,
release `1` and source checksums.

For **each** stage, supply one x86-64 `kernel-ubs` RPM tagged
`vminstall="1"` in that stage's buildinfo, with matching NEVRA and header
digest. It must contain a kernel and matching initrd that boot via
virtio-vsock. Do not assume the
[inspected stock Leap RPM](leap-16-stock-initrd.md) is sufficient.
Supply native `modprobe` and `mkfs.ext4` in each initrd with their loader,
libraries, and configuration.
Each `*-native_boot.sha256`
lists one `sha256  RPM-basename` row per `vminstall` or `preinstall`
entry in that stage. These whole-file digests must match the exact RPMs
served by ResolveInputs; they do not replace the buildinfo header pins.

Both roots must contain the `pesign-obs-integration` RPM pinned in the
fixture's `toolchain.lock`, along with `rpm-build`, `rpm-config-SUSE`,
pesign, OpenSSL, NSS tools, cpio and their dependencies. For Stage1,
resolve the compiler, binutils, make, and matching `kernel-default-devel`
and `kernel-devel` required by the spec. For Stage2, include Perl and xz
for the repackage recipe. A complete resolution for both rounds may
provide identical buildinfo and boot-lock contents under both stage
filenames; each daemon still resolves and boots independently.

Set `UBS_NATIVE_PESIGN_SIGN` to the executable OBS sign client configured
for an isolated test signing service whose key matches `project-cert.pem`.
The test calls it with `-O -h sha256 --bulk-cpio REQUEST` and expects
`REQUEST.sig` alongside the unchanged request. Keep signer configuration
and credentials outside the fixture. From the workspace root:

```sh
UBS_NATIVE_PESIGN_KVM_FIXTURE=/absolute/path/to/fixture \
UBS_NATIVE_KVM_CGROUP=/sys/fs/cgroup/path/to/delegated-test-subtree \
UBS_NATIVE_PESIGN_SIGN=/absolute/path/to/configured/test-sign \
  cargo test --locked -p ubs-worker --test native_pesign_kvm -- --ignored --nocapture
```

The test checks project boot selection and lease-authenticated inputs in
each round. It signs the BRP request from the first commit, passes the
verified uploads to the second daemon, and checks the exact final commit.
It verifies the signatures in the repackaged kernel module and EFI image
and compares the source and exempt RPMs byte for byte.

## Upgrade package workers

Follow the [revision-6 rollout procedure](../helm/ubs/README.md#cut-over-execution-provider-policy-and-workergateway-to-revision-6).
If upgrading from before revision 4, also apply the
[worker configuration and routing migration](../helm/ubs/README.md#cut-over-workergateway-to-revision-4).
Drain the old workers before replacing their binaries. Remove `build.vm_type`.
For KVM, move `build.vm` to `provider.kvm.vm` and native KVM budget settings
to `provider.kvm.budget`. Move the low/high disk watermarks to `provider`.
Configure the package or Yocto workload in `worker.yaml`. For KVM package
workers, supply frozen project VM-install inputs before restoring service.
Remove `build.obs_build`, old VM
swap/filesystem knobs, `worker.threads`, `rollout`, and any runner, fallback
boot, or signed-bundle settings. For an opt-in Podman pool, use the
[RPM](#rootless-podman-rpm-worker) or [Yocto](#rootless-podman-yocto-workers)
procedure to qualify the new host and offers before restoring service.
Do not broaden the project's execution provider policy to use another pool.

Migrate [size settings](#size-settings-and-migration) and validate each
updated configuration with the new binary before restarting. Check
`/readyz` after restart. Do not downgrade the dispatcher while native
workers can still reconnect.

## Build capacity and cgroup delegation

The optional `capacity` block sets the worker's total build budget:
`cpu_millis` (1000 per CPU), `memory`, and `disk`. Use whole-MiB sizes
such as `8GiB` for memory and `64GiB` for disk. Omit any
dimension to infer it at startup. Inference uses host CPU and memory,
reserves at least 1 GiB or 5% of host memory (whichever is larger), and
budgets disk from the space available after startup cleanup, minus 5% and
any remaining cache growth on the same filesystem. The worker also
respects its own cgroup CPU and memory limits; allow at least 1 GiB above
the build budget when setting `MemoryMax`. Startup rejects explicit CPU
and memory capacity that exceeds available resources.

On KVM, a certified disk class describes the sizes the worker is qualified
to run, not how much space is free. `capacity.disk` fixes the class ceiling
before per-build overhead; if omitted, qualification uses the nominal size
of the build filesystem (the workspace filesystem for Yocto, less its
configured `disk_reserve`). An explicit KVM disk budget must fit that
nominal size. Free space after reserves can lower the worker's live
admission budget even with `capacity.disk` set. If filesystem size
reporting can vary, set `capacity.disk` to pin the ceiling. Requalify a
changed ceiling before returning the worker to service.

`worker.slots` remains the maximum number of concurrent builds, but builds
with a resource grant must also fit the remaining budget. When sizing a
KVM worker for full concurrency, add `provider.kvm.vm.overhead` (default 512 MiB)
to each guest's memory. Native KVM charges `provider.kvm.budget.guest_reserved`
separately from QEMU overhead, and reserves additional memory
for preparing the project kernel and initrd.
`provider.kvm.vm.memory` and `provider.kvm.vm.disk` specify the worker's
configured guest sizes. If they do not all fit, the worker warns at
startup. The dispatcher sends an explicit grant; configure the pool's
[cold-start defaults](../helm/ubs/README.md#configure-build-sizing) to fit
the worker's advertised capacity. Set `worker.capabilities` to the
administrator-approved policy labels.

Install the systemd unit with `Delegate=yes`, run `systemctl daemon-reload`,
and validate the configuration before restarting the drained worker.
Native KVM requires writable cgroup v2
delegation for CPU and memory and worker protocol revision 6; it does not
fall back to a less restrictive setup.

### Local CPU and memory overcommit

Native KVM and rootless Podman workers can overcommit CPU and memory for
package and Yocto builds. Set `capacity.cpu_overcommit_ratio` (1 to 4) and
`capacity.memory_overcommit_ratio` (1 to 2) independently. Both accept
fractional numbers and default to `1.0`, which keeps the original budget.
The Kubernetes Pod worker provider does not support overcommit.

Each build's full grant must still fit the unscaled budget, including
applicable provider overhead. The base budget is still bounded by host CPU
affinity, physical RAM and worker cgroup limits. The ratios only raise the
aggregate ceiling for concurrent builds. For a ratio above `1.0`, apply it
to the base CPU budget in millicores or the base memory budget in whole MiB
and round the result down to a whole millicore or MiB. Full charges
for active builds must fit under those aggregate ceilings. Disk and
`worker.slots` still limit concurrency.

For example, on a 96-CPU, 125 GiB host with grants of 10 vCPU and 8 GiB each,
ratios of `2.5` for CPU and `1.5` for memory give a theoretical ceiling of
about 23 concurrent builds (CPU alone allows 24). This ignores host
headroom, supervisor and per-build overhead, disk, and slot limits; size
for the effective budget after accounting for all of them.

Overcommit does not add physical resources, raise cgroup limits, or remove
the need for supervisor headroom. Reserve that headroom separately from
per-build overhead such as QEMU memory. For the Helm KVM worker, configure
the same ratios under `worker.config.capacity`; the chart still derives
the container CPU limit from base `cpu_millis` and the memory limit from
base `memory` plus 1 GiB for the supervisor when those base values are
explicitly set.

Start conservatively, especially with memory. When builds peak together,
CPU contention can slow builds and memory pressure can trigger OOM kills
of builds or the worker. Monitor worker cgroup `cpu.stat` for throttling,
`memory.current` and `memory.peak` for usage, and `memory.events` for OOM
events and kills. On `/metrics`, compare `ubs_worker_resource_capacity`
with `ubs_worker_resource_occupied` for aggregate accounting and watch
`ubs_worker_builds_total` by outcome. Native KVM also reports
`ubs_worker_native_qemu_memory_peak_bytes`.

To roll back, drain the worker, remove the ratio keys (or set both to
`1.0`), validate the updated configuration with `ubs-worker config validate`,
then restart the worker.

### Native KVM sparse root disks

Native KVM creates sparse root images. The guest still sees its full
logical device size; the filesystem inside it also uses some space for
metadata. To opt in to charging less than the full root disk for admission,
set `provider.kvm.budget.root_overcommit_ratio` to an integer from 2 to 4.
The default is 1 (charge the full root disk). No other disk charge is
discounted: staging, output and filesystem reservations still count in
full.

Let `B` be the worker's `capacity.disk` budget after accounting for host
headroom and other startup reservations, `D` the per-build logical disk
grant, `R` the root overcommit ratio, and `I`, `O`, and `F` the per-build
`input`, `output`, and `filesystem` reservations, all expressed
in the same units. Each full build must fit: `D + I + O + F ≤ B`.
For 24 concurrent equal-sized native builds, also check
`24 × (ceil(D/R) + I + O + F) ≤ B`; the worker rounds up in bytes.
For example, with `B = 880 GiB`, `D = 60 GiB`, and the default reservations
of 4, 2, and 1 GiB, a ratio of 2 charges 888 GiB across 24 builds and
does not fit. A ratio of 3 charges 648 GiB and fits the disk budget.
Check CPU, memory, and `worker.slots` separately; the ratio does not
increase `capacity.disk` or the guest disk size.

The worker pauses new builds when it cannot get a valid reading or when
either block or inode usage on the monitored filesystem reaches
`disk_high_percent` (default 85). Admission resumes only when both are at
or below `disk_low_percent` (default 75). Set both under `provider`;
they must satisfy
`0 < disk_low_percent < disk_high_percent < 100`. The worker uses space
available to ordinary users, so filesystem-reserved blocks count toward
usage. It continues sampling while idle and does not interrupt builds
already running.

Monitor `ubs_worker_disk_available_bytes` (last valid reading),
`ubs_worker_disk_pressure_paused` (1 while paused), and
`ubs_worker_disk_sample_errors_total` on `/metrics`. The worker logs
pause and resume transitions. Start with a conservative ratio on a
dedicated filesystem and monitor actual write peaks. Watermarks protect
admission, not existing writers: a burst from running guests or other
processes can still exhaust space. To roll back overcommit, drain the
worker, set `root_overcommit_ratio: 1`, validate, and restart. Root images remain
sparse and watermark protection remains active.

## Single worker

The legacy `ubs-worker.service` continues to use `/etc/ubs/worker.yaml`.
For a release install, the binary, units and sample configuration are
included in the verified `ubs-worker` archive. Use the
[production install paths and atomic replacement procedure](../release/README.md#install-on-linux)
and keep any existing configuration and secrets. The commands below are
for a fresh installation from a source checkout:

```sh
sudo install -m 0755 target/release/ubs-worker /usr/bin/ubs-worker
sudo install -d -m 0755 /etc/ubs
sudo install -m 0644 deploy/worker/worker.example.yaml /etc/ubs/worker.yaml
sudo install -d -m 0700 /etc/ubs/secrets/oidc
sudo install -o root -g root -m 0600 /secure/path/client-secret \
  /etc/ubs/secrets/oidc/client-secret
sudoedit /etc/ubs/worker.yaml
```

Set a unique `worker.id` for each worker and set `worker.pool` to the
pool intended for its builds. Keep secrets in separate files, never inline or in
environment variables. If a TLS endpoint uses a private CA, set its
`ca_file`. For client TLS, set the gateway's `cert_file` and `key_file` and/or
the storage `client_identity_file` (certificate chain and private key in one
PEM). Install private keys and the combined identity with mode `0600`.

```sh
sudo /usr/bin/ubs-worker config validate --config /etc/ubs/worker.yaml
sudo install -m 0644 deploy/worker/ubs-worker.service \
  /etc/systemd/system/ubs-worker.service
sudo systemctl daemon-reload
sudo systemctl enable --now ubs-worker
sudo journalctl -u ubs-worker -f
curl -fsS http://127.0.0.1:9464/readyz
```

Readiness indicates a live worker session. Use `/livez` for process
liveness and `/metrics` for monitoring; keep the listener private. The unit
validates the configuration before starting. Use `ubs-worker config schema`
for the full settings, and `systemctl stop ubs-worker` to drain. If you
increase the shutdown limits, set `TimeoutStopSec` in a systemd drop-in to
allow twice `worker.shutdown_grace` plus `build.kill_grace` and time for
final cleanup. If the gateway requires an upgrade, install the requested
worker version; the old version exits after draining.

## Staging and production workers on one host

Use `ubs-worker@.service` when running workers for different pools on the
same host. The instance name selects `/etc/ubs/worker-<instance>.yaml`;
each unit validates and runs that file. Give each instance a distinct
`worker.id`, its intended pool name, and the worker-role credential for
its environment. Do not share credentials across Staging and production
or set a shared `UBS_WORKER_ID` override.

The examples run the `staging` and `prod` KVM instances side by side.
Replace the example IDs and pools with the provisioned values. The
[Staging deployment](../staging/README.md#connect-an-external-worker)
provisions the Staging issuer and `ubs-worker-staging-primary` client.
Replace the production client ID and `example.invalid` URLs with the
production settings. Allow only the storage origins for
each environment: srcstore serves source inputs; repostore serves binary
inputs and accepts result uploads. Keep the origin lists free of paths.

`worker-staging.yaml`:

```yaml
worker:
  id: stag-builder-01-primary
  pool: staging-kvm
  slots: 1
  jobs: 2
gateway:
  url: https://grpc.ubs-stag.jcsmt.com:443
oidc:
  issuer: https://sso.ubs-stag.jcsmt.com/realms/ubs-staging
  client_id: ubs-worker-staging-primary
  client_secret_file: /etc/ubs/secrets/staging/client-secret
storage:
  trusted_origins:
    - https://srcstore.ubs-stag.jcsmt.com
    - https://repostore.ubs-stag.jcsmt.com
build:
  root_dir: /var/lib/ubs-worker-staging/roots
provider:
  kind: kvm
  kvm:
    vm:
      memory: 2GiB
      disk: 16GiB
    budget: {}
workloads:
  package:
    formats: [rpm]
cache:
  dir: /var/cache/ubs-worker-staging
  size: 10GiB
telemetry:
  listen: 127.0.0.1:9464
```

`worker-prod.yaml`:

```yaml
worker:
  id: prod-builder-01
  pool: prod-builders
  slots: 1
  jobs: 2
gateway:
  url: https://grpc.prod.example.invalid:443
oidc:
  issuer: https://id.example.invalid/realms/ubs-prod
  client_id: ubs-worker-prod
  client_secret_file: /etc/ubs/secrets/prod/client-secret
storage:
  trusted_origins:
    - https://srcstore.prod.example.invalid
    - https://repostore.prod.example.invalid
build:
  root_dir: /var/lib/ubs-worker-prod/roots
provider:
  kind: kvm
  kvm:
    vm:
      memory: 2GiB
      disk: 16GiB
    budget: {}
workloads:
  package:
    formats: [rpm]
cache:
  dir: /var/cache/ubs-worker-prod
  size: 10GiB
telemetry:
  listen: 127.0.0.1:9465
```

Install the shared binary at `/usr/bin/ubs-worker` as above, then install
the configurations and credentials:

```sh
sudo install -d -m 0755 /etc/ubs
sudo install -o root -g root -m 0644 worker-staging.yaml worker-prod.yaml /etc/ubs/
sudo install -d -o root -g root -m 0700 /etc/ubs/secrets/staging /etc/ubs/secrets/prod
sudo install -o root -g root -m 0600 /secure/path/staging-client-secret \
  /etc/ubs/secrets/staging/client-secret
sudo install -o root -g root -m 0600 /secure/path/prod-client-secret \
  /etc/ubs/secrets/prod/client-secret
sudo /usr/bin/ubs-worker config validate --config /etc/ubs/worker-staging.yaml
sudo /usr/bin/ubs-worker config validate --config /etc/ubs/worker-prod.yaml
```

Validation is local: it does not connect to the gateway or obtain an OIDC
token. If using mTLS, put each instance's private keys and combined identity
PEM in its own secret directory, owned by root with mode `0600`.

If the legacy unit is installed and conflicts (for example, it listens on
`9464`), drain and disable it before starting the instances:

```sh
sudo systemctl disable --now ubs-worker.service
```

Install the template, then start and check each instance separately. After
each start, allow time to establish the gateway session before checking
`/readyz`. The private `/metrics` endpoint uses the same loopback port.

```sh
sudo install -m 0644 deploy/worker/ubs-worker@.service /etc/systemd/system/ubs-worker@.service
sudo systemctl daemon-reload
sudo systemctl enable --now ubs-worker@staging.service
curl -fsS http://127.0.0.1:9464/readyz
sudo systemctl enable --now ubs-worker@prod.service
curl -fsS http://127.0.0.1:9465/readyz
sudo journalctl -u ubs-worker@staging.service -u ubs-worker@prod.service
```

Stop one instance to drain only that worker; the other should stay ready:

```sh
sudo systemctl stop ubs-worker@staging.service
curl -fsS http://127.0.0.1:9465/readyz
sudo systemctl start ubs-worker@staging.service
```

Use the same procedure with the names and ports swapped to drain `prod`.

### Host resources

Keep each instance's `build.root_dir` and `cache.dir` separate from each
other and from all other instances. The examples use the template's
instance-specific state and cache directories. Native KVM creates disposable
disks under `build.root_dir`; no VM image paths need to be configured
separately. Both instances share `/dev/kvm` and `/dev/vhost-vsock`.

`worker.slots` is per instance; the example permits two concurrent builds
on the host. Budget CPU, memory and disk for the sum of all instances'
slots (including KVM overhead), caches and host overhead.
Inferred budgets do not reserve resources for other worker instances.
Set per-instance capacity and cgroup limits when sharing a host. To
control CPU, memory and I/O on a cgroup v2 host, use
`sudo systemctl edit ubs-worker@staging.service` (or the other instance) and
set `CPUQuota`, `MemoryMax` or `IOWeight` in a `[Service]` drop-in. The
template has commented examples; no budgets are enabled by default.

Separate units and directories are not a security boundary: both services
run as root. They also share `/usr/bin/ubs-worker` and its installed
version. Coordinate upgrades across both instances; each uses the new
binary on its next start.

For Kubernetes, see [the chart's worker settings](../helm/ubs/README.md#build-workers).
