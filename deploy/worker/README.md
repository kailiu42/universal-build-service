# Run an UBS worker with systemd

Use a dedicated Linux build host. The systemd examples run as root. For
official Linux packages, follow the
[release verification and installation guide](../release/README.md) before
installing the worker. On x86-64, systemd package workers use native KVM
for RPM, Debian, Arch, and Alpine builds. On AArch64, native package KVM
supports RPM only. The [Pod worker](../helm/ubs/docs/k3s-pod-worker.md)
remains a separate route. The [Yocto pools](#yocto-workers-kvm-or-rootless-podman)
keep their own backends.

Provide a WorkerGateway URL, an OIDC client authorized for workers and
the HTTPS origins serving source inputs, binary inputs and result uploads.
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
| `build.vm` | `memory: 2048` | `memory: 2GiB` | Static guest RAM |
| `build.vm` | `disk: 16384` | `disk: 16GiB` | Static guest disk size |
| `build.vm` | `overhead: 512` | `overhead: 512MiB` | Host memory reserved per KVM build |
| `build.native_kvm` | `input_mib: 4096` | `input: 4GiB` | Staging, input disk, and temporary boot files |
| `build.native_kvm` | `output_mib: 2048` | `output: 2GiB` | Limit for returned package files |
| `build.native_kvm` | `filesystem_mib: 1024` | `filesystem: 1GiB` | Log, staging metadata, and filesystem allowance |
| `build.native_kvm` | `guest_reserved_mib: 512` | `guest_reserved: 512MiB` | Guest system RAM in addition to VM overhead |
| `kubernetes` | `disk_overhead_mib: 512` | `disk_overhead: 512MiB` | Per-build ephemeral storage overhead, separate from the build disk |
| `yocto` | `disk_reserve_bytes: 8589934592` | `disk_reserve: 8GiB` | Free disk space to leave for Yocto |
| `cache` | `size: 10737418240` | `size: 10GiB` | Shared binary cache limit |
| `build` | `logsizelimit: 500000000` | `logsizelimit: 500000000B` | Maximum build log size |

The old keys are rejected, so replace them rather than adding the new keys
alongside them. Only `yocto.disk_reserve`, `cache.size`, and
`build.logsizelimit` accept any positive byte count. All the other sizes in
the table must be exact multiples of `1MiB`: `1024KiB` works, but `1025KiB`
does not, and nothing is rounded. Every size must fit in an unsigned
64-bit byte count. `build.vm` and `build.native_kvm` sizes are additionally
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

## Worker isolation

Projects without an explicit isolation policy require a VM (`vm`).
KVM workers satisfy the default. Route repositories intended for native KVM
to a KVM worker pool; a separate Pod worker pool can serve projects whose
policy admits its runtime. See [worker pool routing](../helm/ubs/README.md#build-workers).
If no worker matches the effective policy, jobs stay `scheduled` with a
`details` message rather than falling back to weaker isolation.

See [building the project kernel package](kernel-obs-build/README.md) for
the RFC-0010 source recipes. Bootstrap them in container/chroot builds
before configuring KVM consumers; importing a recipe does not enable
additional worker formats.

## Recipe check qualification

Builds leave recipe tests to the tool by default. Only RPM jobs can disable
recipe tests on the native package routes, and only with an accepted worker
profile. The four-format KVM rollout does not change this gate.

After verifying a native profile against RFC-0009 §8, an operator can set
`recipe_check_acceptance` to an absolute path to a protected JSON record. Keep
the failed enabled build (with the marker), successful disabled build (without
the marker and with all packages), and successful enabled build (with the
marker) as separate, reviewable runs of the exact profile. Record their IDs
as `enabled_failure_run`, `disabled_success_run`, and `enabled_success_run`.
The record also needs `capability` (`recipe-check-v1:<format>`), `architecture`,
`isolation`, `profile`, and `image`. For native KVM, use `recipe-check-v1:rpm`,
`kvm`, and the v5 boot-composition SHA-256 for both `profile` and `image`.
Repeat qualification when the composition changes; a v4 composition does
not qualify a v5 boot.
For native Kubernetes, use the native runtime name, `profile_digest`, and
the exact digest-pinned build image. The record is an operator sign-off on
the evidence, not a substitute for running acceptance. It must be a regular
file owned by root or the worker account and not writable by group or
other users.

Absent, invalid, or mismatched records leave the capability off. Removing
the record prevents new admission and lease recovery; disconnected workers
drop the capability from their next Hello.

## Yocto workers: KVM or rootless Podman

Use a dedicated worker pool and an unprivileged service account. Delegate the
cgroup v2 `cpu`, `memory`, and `pids` controllers (`Delegate=yes`). Use
`build.vm_type: kvm` for the default `vm` policy or explicit `kvm` isolation.
Yocto KVM uses `/usr/bin/qemu-system-x86_64`, `mke2fs`, and `fallocate`.
Give the service account access to `/dev/kvm` and `/dev/vhost-vsock` and
enable unprivileged user namespaces for virtiofsd. Use a virtiofsd build that
supports `--translate-uid` and `--translate-gid`; set `yocto.virtiofsd` if its
path differs from `/usr/libexec/virtiofsd`.

Install the `manifest.json`, kernel, initramfs, and `rootfs.ext4` produced by
`images/yocto-executor/build.sh` together in a trusted release directory.
Make the directory writable only by the administrator or the worker. To
upgrade, install a new directory and restart the service; never overwrite
the live artifacts in place. Set the digest to the manifest's `oci.digest`.
The daemon verifies each guest file against that manifest before accepting
work and keeps the verified files open. A failed check does not fall back
to Podman.

```yaml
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

For the Podman pool, set `build.vm_type: podman` and replace `manifest` with
`image: localhost/ubs-yocto-executor:scarthgap`. Load the pinned image under
the worker account and use the OCI manifest digest, not the image ID. The
Podman pool can only serve jobs the dispatcher permits to use container
isolation (`any`).

Both backends advertise `yocto` after preflight; do not add it to
`worker.capabilities`. The source shard
origins use the existing `storage` TLS settings and the cachestore has its
own trust roots.

Create the cache and workspace directories with mode `0700` on the same local
ext4 or XFS NVMe filesystem, separate from `build.root_dir`. Each attempt gets
a private writable workspace; it cannot write the shared trees or download
mirror. Reserve free space and inodes with `yocto.disk_reserve` and
`min_free_inodes`. Podman disk limits are enforced by sampling, not hard
filesystem quotas. Tune `capacity` for the local disk and memory budget;
when the dispatcher omits a grant, each slot uses its share of that budget.
KVM uses the grant for vCPUs, CPU quota, guest RAM, and disk. It reserves
additional host memory for QEMU and virtiofsd; the disk grant covers both
the disposable ext4 job disk and staging on the host. Guests have no NIC.

## Native package KVM worker

Set `build.native_kvm` to enable the package worker. The worker does not
need obs-build:

```yaml
build:
  root_dir: /var/lib/ubs-worker/roots
  vm_type: kvm
  native_kvm: {}
```

After KVM host preflight, the worker advertises format capabilities
automatically. Do not add them to `worker.capabilities`.

| Recipe | Frozen package format | Capability |
| --- | --- | --- |
| `.spec` | RPM | `native-kvm-rpm-v1` |
| `.dsc` | DEB (`amd64` package, `x86_64` worker and repository) | `native-kvm-deb-v1` |
| `PKGBUILD` | Arch (`.pkg.tar.gz`, `.pkg.tar.xz`, `.pkg.tar.zst`) | `native-kvm-arch-v1` |
| `APKBUILD` | APK | `native-kvm-apk-v1` |

These are native builds, not cross builds. Non-RPM KVM jobs need a
resource grant and a matching project recipe and repository configuration;
Alpine requires `Type: apk`, `Binarytype: apk`, and `Repotype: apk`. Native
KVM negotiates the project-boot worker protocol and does not connect at
an older revision. PESIGN and project certificate/key recipe directives
remain RPM-only on the native KVM route.

For each attempt, the worker selects `kernel-obs-build` from the project's
frozen `VMinstall` inputs. The published package must match the recipe
format and native architecture and contain the kernel and raw initrd as
root-level regular `.build.kernel.kvm` and `.build.initrd.kvm` files. The
raw initrd must already contain the required early boot tools and their
loader, libraries, and configuration; the worker no longer imports a
tool closure from other packages. The agent comes from the pinned native
`ubs-guest-agent` VM-install input when selected, otherwise from the
worker binary. Invalid selected agent material does not fall back to the
embedded agent. The worker does not read host boot files or retry with
another boot chain.

With the current dispatcher, jobs without frozen bootstrap evidence stay
scheduled. If an assignment reaches the worker but its verified package
cannot supply usable boot material, the attempt fails as `ProjectBoot`;
storage or host faults and cancellation are handled separately. Before
upgrading a pool, verify the complete replacement boot package through
the consumer repository's path. The
[Leap 16 initrd inspection](kernel-obs-build-initrd.md) documents why the
inspected stock RPM is not sufficient. The
[native KVM acceptance fixture](../../crates/ubs-worker/tests/native_kvm.rs)
validates a project boot RPM on a disposable host.

The `selected native KVM boot inputs` event (`stage=Select`) records
`run`, `target_project`, `target_repository`, and `target_arch`. The
separate `repository` field identifies the boot package's source, not
necessarily the build target. Other fields are `source`, `format` (the
builder `RecipeFormat` enum name), `object` (the exact boot package
SHA-256), `isa`, `machine`, `transport`, and `protocol_minor`.
`kernel`, `initrd`, `overlay`, `final_initrd`, `profile`, `agent`, and
optional `agent_object` give the SHA-256 of the kernel, raw initrd,
generated overlay, final initrd passed to QEMU, trusted profile, agent
binary, and selected agent package,
respectively. `composition` is the v5 boot-composition SHA-256. Use these
fields instead of the former `rpm`, `agent_rpm`, and `tool_closure` fields.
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
Upgrade the dispatcher and workers before enabling PESIGN
for the project or package. Each round independently uses its own frozen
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

For **each** stage, supply one x86-64 `kernel-obs-build` RPM tagged
`vminstall="1"` in that stage's buildinfo, with matching NEVRA and header
digest. It must contain a kernel and matching initrd that boot via
virtio-vsock. Do not assume the
[inspected stock Leap RPM](kernel-obs-build-initrd.md) is sufficient.
Supply native `modprobe` and `mkfs.ext4` in each initrd with their loader,
libraries, and configuration.
Do not tag an `ubs-guest-agent` RPM for VM install in this fixture:
the test exercises the embedded agent. Each `*-native_boot.sha256`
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

Upgrade the dispatcher to worker protocol revision 3 first. Drain the old
workers before replacing their binaries. For RPM/KVM, set `build.vm_type: kvm`,
set `build.native_kvm: {}` (or use the budget overrides above), and supply
project VM-install inputs before restoring service. Remove `build.obs_build`,
`build.vm.swap`, `build.vm.filesystem`, `worker.threads`, `rollout`, and any
old runner, fallback boot, or signed-bundle settings under `build.native_kvm`.
Ordinary `podman`, `chroot`, `lxc`, and `qemu` worker configurations no
longer start. Move Debian, Arch, and Alpine repositories to a compatible
native Pod pool without relaxing existing VM requirements.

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
the build budget when setting `MemoryMax`. Startup rejects explicit
capacity that exceeds available resources.

`worker.slots` remains the maximum number of concurrent builds, but builds
with a resource grant must also fit the remaining budget. When sizing a
KVM worker for full concurrency, add `build.vm.overhead` (default 512 MiB)
to each guest's memory. Native KVM charges `build.native_kvm.guest_reserved`
separately from QEMU overhead, and reserves additional memory
for preparing the project kernel and initrd.
For static builds, use `build.vm.memory` and `build.vm.disk` as the
guest sizes. If the configured static builds cannot all fit, the worker
warns at startup. Builds without a grant still use the static arguments
and are admitted by slot count. Set `worker.capabilities` to the list of
capabilities the worker should advertise to the dispatcher.

Install the systemd unit with `Delegate=yes`, run `systemctl daemon-reload`,
and validate the configuration before restarting the drained worker.
Native KVM requires writable cgroup v2
delegation for CPU and memory and worker protocol revision 3; it does not
fall back to a less restrictive setup.

### Native KVM sparse root disks

Native KVM creates sparse root images. The guest still sees its full
logical device size; the filesystem inside it also uses some space for
metadata. To opt in to charging less than the full root disk for admission,
set `build.native_kvm.root_overcommit_ratio` to an integer from 2 to 4.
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

On workers configured with `build.native_kvm`, the worker pauses new
builds when host usage on the `build.root_dir` filesystem reaches
`disk_high_percent` (default 85), or when it cannot get a valid reading.
Admission resumes only at or below `disk_low_percent` (default 75). Set
both under `build.native_kvm`; they must satisfy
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

Set a unique `worker.id` for each worker and select the `worker.pool` registered
with the gateway. Keep secrets in separate files, never inline or in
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
`worker.id`, a pool configured at the gateway, and an OIDC client authorized
for that pool. Do not set a shared `UBS_WORKER_ID` override.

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
  pool: staging-primary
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
  vm_type: kvm
  native_kvm: {}
  vm:
    memory: 2GiB
    disk: 16GiB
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
  vm_type: kvm
  native_kvm: {}
  vm:
    memory: 2GiB
    disk: 16GiB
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
