# Build workers on K3s

`podWorker` is off by default. It runs a UBS controller Deployment and creates
one ordinary Kubernetes Job per attempt for either packages (RPM, Debian, Arch,
and Alpine) or build-only Yocto (Scarthgap). A controller offers one of those
workloads, not both. Each Job uses private, bounded, disk-backed `emptyDir`
volumes. No Job uses the controller's state claim, another PVC, a scratch
claim, or a sidecar. Do not enable a pool before independent security signoff
for the target runtime and cluster.

## Prerequisites

- Kubernetes 1.36 or newer (including K3s at that Kubernetes version),
  NodeRestriction, ValidatingAdmissionPolicy, and an enforced NetworkPolicy
  implementation. Reserve dedicated Linux build nodes; neither the controller
  nor UBS services should run on those nodes. Set an administrator-managed
  `ubs.io.node-restriction.kubernetes.io/build` label on the selected nodes.
  The runtime, filesystem and kubelet must support the configured Pod
  isolation, ephemeral-storage accounting and Pod PID limits.
- Use either the node's normal runtime with **Kubernetes user namespaces**
  (`hostUsers: false`, no RuntimeClass) or an installed **Kata** RuntimeClass
  with the expected VM handler and declared `overhead.podFixed` CPU and memory.
  Select your dedicated node pool with `node_selector` in either case. For a
  tainted Kata pool, put the necessary toleration in RuntimeClass scheduling.
  Do not use a RuntimeClass that falls back to the node's normal runtime.
- For user namespaces, AppArmor must be enabled and enforcing on every
  selected worker node. Install the supplied profile on these nodes, not
  in the build image. Preserve the profile exactly; do not replace it with
  `Unconfined` or widen the mount rules when adapting the deployment.
- Provide a fixed, reserved, reachable IPv4 address serving **only** the
  trusted UBS storage gateway on TCP 443. Its certificate must cover
  `storage_hostname`. Use an address whose policy enforcement does not
  depend on Service DNAT order. No network plugin or ambient policy may add
  job access to DNS, node-local services, the control plane, infrastructure
  endpoints or other networks. Enforce this at the node/network layer as
  needed, particularly for destinations not covered by standard Kubernetes
  NetworkPolicy. Storage must support the worker's long-running GETs and
  8 MiB PATCH bodies. Jobs authenticate with their rotating, job-scoped
  tickets, not storage mTLS keys.
- Create a dedicated namespace such as `ubs-builds` before installing Helm.
  It is configurable and must not be a system or release namespace. Allow
  the UBS build capabilities through Pod Security Admission for this namespace
  (`pod-security.kubernetes.io/enforce=privileged` when PSA is enabled).
  Helm installs separate fail-closed admission policies and a storage-only
  NetworkPolicy there; it does not provision the namespace or Kata RuntimeClass.
  Do not inject sidecars, service-account tokens, registry credentials, mesh,
  or cloud workload identity there.
  Give no tenant or unrelated controller direct write access. Audit Job
  inputs, ticket Secrets and Pod data at metadata level, without request
  or response bodies. The release
  namespace needs to permit the trusted controller's UID 0 for its mode
  `0600` secret files and its volume; the controller is not privileged and
  drops all capabilities.

On each selected **user namespace** node, from the repository root:

```sh
sudo install -m 0644 deploy/worker/apparmor/ubs-pod-build.apparmor \
  /etc/apparmor.d/ubs-pod-build
sudo apparmor_parser -r /etc/apparmor.d/ubs-pod-build
sudo aa-status
```

Confirm `ubs-pod-build` is listed in enforce mode. The profile permits
the same mount set as UBS-334 at the executor's fixed build root. Keep
the node setup and runtime versions reviewed when upgrading K3s,
containerd, its OCI runtime, or the kernel.

## Install the controller

Build and push the [pod-worker image](../../../container/README.md); use
the registry's digest for the published image or multi-platform index.
Set up the [worker gateway](../README.md#worker-gateway) and use an OIDC
client with the worker audience and role, separate from API credentials.
Create its credential Secret `build-controller-oidc` in the release namespace with the
`client-secret` key. A private CA can be configured with
`global.trustedCA`; it must be a ConfigMap with a public `ca.crt` bundle,
not a key.

Use these values for a worker-only release, replacing the example hostnames,
IP and digest before installing. These values use the default Package
workload; see [Build-only Yocto](#build-only-yocto) for the Yocto overlay.

```yaml
global:
  image:
    registry: registry.example.net/ubs
migrations:
  enabled: false
routing:
  mode: none
podWorker:
  enabled: true
  image:
    digest: "sha256:<published-64-digit-digest>"
  nodeSelector:
    ops.example.net/pool: trusted-services
  oidc:
    existingSecret: build-controller-oidc
  workspace:
    size: 32Gi
  config:
    worker:
      pool: k3s-pilot
      slots: 2
    gateway:
      url: https://worker.example.net
    oidc:
      issuer: https://id.example.net/realms/ubs
      client_id: ubs-worker
    storage:
      trusted_origins: [https://storage-build.example.net]
    capacity:
      cpu_millis: 4000
      memory: "8GiB"
      disk: "64GiB"
    kubernetes:
      namespace: ubs-builds
      owner: k3s-pilot-controller
      mode: userns
      apparmor_profile: ubs-pod-build
      storage_ip: 192.0.2.17
      storage_hostname: storage-build.example.net
      node_selector:
        ubs.io.node-restriction.kubernetes.io/build: userns
      input_budget: "1GiB"
      output_budget: "1GiB"
      disk_overhead: "4GiB"
```

For Kata, set `mode: kata` and `runtime_class` to the installed RuntimeClass
name (a nonempty DNS label), omit `apparmor_profile`, and select the Kata
node pool. Do not set `runtime_class` in `userns` mode. `mode` selects the
chart's admission rules and is not written to the worker configuration;
the worker selects Kata when `runtime_class` is present. Match the namespace
and selector to one controller; `owner` is its stable worker ID. Set
`podWorker.nodeSelector` to your trusted services node pool separately.
Install only one Pod worker controller release per build namespace. Use a
distinct owner (worker ID) across the gateway's pools.
Keep the owner and its claim unchanged through restarts and upgrades.
A `ReadWriteOnce` claim holds private controller state and cache, not Job
volumes. Do not expose its recovery records to build Pods. After restart, a
Package attempt can resume only if its saved Job still matches the configured
environment and the original dispatcher replica still has the live lease
binding. The controller cleans up saved Yocto attempts instead of resuming
them or publishing their results. For recovery across loss of the controller
node, use a StorageClass that can reattach the volume on another eligible
node; K3s `local-path` cannot do that.
All three capacity fields are required. Memory and disk are quoted binary
size strings and must be exact multiples of MiB. CPU stays an integer in
millicores. Budget Job storage and runtime overhead for each concurrent
build, including Kata VM overhead. Budget `podWorker.resources` separately
for the controller.

When restricting release egress with `networkPolicy.egress.enabled`,
set `networkPolicy.allow.podWorker.egress` to the DNS, Kubernetes API,
worker gateway, issuer, and storage endpoints. The separate
build namespace always has deny-by-default ingress and egress, with the single
storage IP exception. Interactive Pod access and port forwarding are denied.
It uses narrowly scoped fail-closed admission and grants namespace-local build
capabilities only to the Package build phase. Do not grant general privileged
Pods access to this namespace.

### Job storage and migration

Stop dispatch to an older pool and let its controller drain. Confirm there
are no outstanding Jobs or saved attempts before changing the configuration
or removing the old platform. If cleanup is incomplete, keep dispatch
stopped and reconcile with the old controller and configuration. Do not
delete the state claim to force an upgrade. Use a fresh build namespace for
the new pool; it cannot adopt the older Pod worker's attempts.

Remove the old scratch and native profile configuration and
`podWorker.config.build.vm_type`; do not supply a separate
`podWorker.config.provider`. The chart sets `workloads.package.images`
for `podWorker.config.workloads.package.formats` (RPM, Debian, Arch and Alpine
by default) using the same digest-pinned image for the controller and all
Package Job phases. Do not set images per format in Helm values. Pod workers
do not support PESIGN.

For Package Jobs, the dispatcher grants disk for `/work`. The worker adds
`input_budget` and `output_budget` (each defaults to `1GiB`) for `/input` and `/output`,
and `disk_overhead` (defaults to `4GiB`) for writable layers and logs.
The sum is each build container's ephemeral-storage request and limit;
the three `emptyDir` volumes have their own size limits. These budgets are
quoted binary size strings aligned to MiB; `input_budget` must be at least
`2MiB`. `capacity.disk` must exceed the three configured allowances and
cover the sum of the complete budgets of concurrent Jobs. This is a budget
assigned to the controller, not a measurement of node free space.
Kubelet accounts `emptyDir` as local ephemeral storage and can evict Pods
under disk pressure; these volumes do not reserve space or inodes.

| Package phase | Writable `emptyDir` mounts | Read-only `emptyDir` mounts | Job input and tickets |
|---|---|---|---|
| `fetch` init | `/input` | — | `/job`, download ticket |
| `build` init | `/work`, `/output` | `/input` | None |
| `transfer` | — | `/output` | `/job`, download and upload tickets |

```sh
kubectl create namespace ubs-builds
kubectl label namespace ubs-builds pod-security.kubernetes.io/enforce=privileged
helm upgrade --install pilot deploy/helm/ubs --namespace ubs \
  --values ./pod-worker-values.yaml --wait --timeout 5m
```

### Build-only Yocto

Use a separate release, stable controller ID, and dedicated build namespace
for Yocto. Start with the controller values above and save this overlay as
`yocto-workload-values.yaml`. Omitting `workloads` selects the default Package
pool. If you set `workloads`, exactly one of `package` and `yocto` must be
non-null. If another values file sets `package`, use `package: null` in the
Yocto overlay to clear it.

```yaml
podWorker:
  config:
    worker:
      pool: yocto-pilot
      hostarch: x86_64
    kubernetes:
      namespace: ubs-yocto-builds
      owner: yocto-pilot-controller
      node_selector:
        kubernetes.io/arch: amd64
    workloads:
      yocto:
        workspace_dir: /var/lib/ubs-worker/yocto-workspace
        cache_dir: /var/lib/ubs-worker/yocto-cache
        trusted_origins: [https://storage-build.example.net]
        cachestore_url: https://storage-build.example.net
        executors:
          scarthgap:
            image: "registry.example.net/ubs/yocto-executor@sha256:<published-64-digit-digest>"
```

After preparing the runtime and namespace as described above, install with
both values files:

```sh
helm upgrade --install yocto-pilot deploy/helm/ubs --namespace ubs \
  --values ./pod-worker-values.yaml --values ./yocto-workload-values.yaml \
  --wait --timeout 5m
```

Use distinct directories on the controller's state claim. Both the
`trusted_origins` list and `cachestore_url` must use the configured
`kubernetes.storage_hostname` over HTTPS on port 443. Use an HTTPS origin,
not a URL with a base path. Publish the required artifact and cache routes on
that gateway; don't add another destination to the Job's egress policy. For
a private CA, configure `global.trustedCA` and set
`podWorker.config.workloads.yocto.cachestore_ca_file: /etc/ubs/ca/ca.crt`.
Do not provide source credentials or source network settings to the Pod
worker.

Publish the [Yocto executor](../../../../images/yocto-executor/README.md) without
changing the OCI manifest digest. Use that digest in both the chart and the
[scheduler's pinned Scarthgap configuration](../README.md#configure-yocto-scheduling).
The chart supplies the
controller's pinned image as `provider.kubernetes.worker_image` for the
trusted fetch and transfer phases; only the non-root build phase uses the
executor image. Kubernetes `fetch` here means staging already prepared
inputs from UBS storage, not running Yocto's source-fetch preparation step.

| Yocto phase | Writable `emptyDir` mounts | Read-only `emptyDir` mounts | Job input and tickets |
|---|---|---|---|
| `fetch` init | `/ubs/{bitbake,layers,downloads,sstate-mirror,work}`, `/output` | — | `/job`, download ticket |
| `build` init | `/ubs/work`, `/tmp` | `/ubs/{bitbake,layers,downloads,sstate-mirror}` | None |
| `transfer` | `/output` | `/ubs/work` | `/job`, download and upload tickets |

Size the disk grant for `/ubs/work`, `input_budget` for the staged BitBake,
layers, downloads, and sstate together, `output_budget` for transfer staging,
and `disk_overhead` for temporary files, writable layers, and logs. Test with
representative input and output sizes. Fetch can briefly hold one verified
snapshot twice while installing it on its read-only build mount. For large
input budgets, leave room for that copy in the Job's total ephemeral-storage
request (in addition to temporary files and logs). For both user namespaces and Kata,
verify that the executor sees `/ubs/work` on a supported filesystem and that
it can write to its work and temporary volumes as UID/GID 1000.

The build runs a single `bitbake -k` against the prepared inputs and local
cache mirror, with BitBake network access disabled. Kubernetes NetworkPolicy
applies to the whole Pod, so the build container shares the storage gateway
IP exception with fetch and transfer. The build has no ticket, service-account
token, or cache, gateway, or source credentials. Make sure the gateway does
not grant anonymous access to protected objects. Do not use this deployment
for workloads that require the build container to have no network route at
all.

Keep separately deployed, authorized KVM or Podman workers able to run Yocto
resolve, plan, and fetch. For each build relying on this controller, those
preparation offers must be in the same eligible dispatcher pool, meet the
build's effective isolation policy and other routing requirements, and match
the architecture, Scarthgap release, and executor digest. Kubernetes workers
do not advertise preparation support; without an eligible preparation worker,
the build cannot progress to this pool's Kubernetes execution stage.
Kata can satisfy VM isolation; user namespaces require policy permitting them.
Kubernetes Jobs do not provide a hard disk sizing contract. Route Yocto
workloads requiring hard disk sizing only to native KVM, not to Kata, user
namespaces, or Podman.

### Route builds to the pool

Use the revision-5 dispatcher and follow the
[rollout procedure](../README.md#yocto-check-policy-and-workergateway-revision-5)
if replacing older workers. Native Kubernetes Package workers require an
explicit `AssignJob.grant`. For each native Package pool, set
`dispatcher.sizing.pools.<pool>.fixed_package_resources` in standalone
configuration, or use the following on the **dispatcher** Helm release:

```yaml
dispatcher:
  config:
    dispatcher:
      sizing:
        pools:
          k3s-pilot:
            default_disk_bytes: 21474836480
            fixed_package_resources:
              cpu_request_millis: 1000
              cpu_limit_millis: 2000
              memory_bytes: 1073741824
```

Replace the example numbers with the pool's reviewed CPU and memory shape,
preserving a distinct CPU request and limit where needed. The worker's
`capacity` is aggregate; it does not set per-Job resources. Set
`default_disk_bytes` to the initial `/work` budget for packages without
a measured disk peak. Later grants use the known peak. A confirmed OOM
can queue a bounded retry with a higher memory requirement; a pool whose
configured memory cannot meet that requirement cannot take it. Storage
budget eviction does not trigger a resource retry.

Verify the complete grant, including the workspace budget, before directing
builds to the pool. Do not treat an absent or incompatible grant as
permission to use static worker defaults. Drain the pool before changing
its approved resource shape.

Group repositories by intended pool and set `worker_pool` and any
required policy labels on their project or package policies. The dispatcher
matches the frozen package format within the permitted pool. Kata
satisfies the default VM requirement; user namespaces do not. A strict
`kvm` policy does not select Kata. Do not automatically relax isolation
to migrate a project; see [Build workers](../README.md#build-workers).
Debian builds require `.dsc` and its declared sources; convert standalone
`debian.control` recipes before migrating. `debbuild` is not supported.

## Benign validation

On the selected K3s cluster, confirm the policies have no CEL
type-checking warnings and that the controller became ready:

```sh
for kind in job pod input ticket access; do
  kubectl get validatingadmissionpolicy "ubs-build-ubs-builds-$kind" -o json |
    jq -e '.status.typeChecking and ((.status.typeChecking.expressionWarnings // []) | length == 0)'
done
kubectl -n ubs rollout status deployment/pilot-pod-worker --timeout=90s
kubectl -n ubs-builds get jobs,pods -l ubs.build/owner=k3s-pilot-controller
```

If startup or an attempt fails, look at the controller logs and any Job
scheduling or admission events; do not bypass the admission checks or
change the isolation mode to get it running.

For a Package controller, use a test project with a small known-good package,
select the pilot pool and an isolation policy that permits that runtime, and
request a rebuild. Roll out the dispatcher that sends
`AssignJob.grant` before using the Kubernetes worker for builds. Verify
via the UBS CLI (`ubsc results`) and the OBS build log that the build
completed and the resulting package arrived in repository storage. Watch the
Job Pod by its owner label:
it should show `fetch` and `build` as init containers and `transfer` as
the only regular container. Check that successful runs remove their Job
and companion objects; finished Jobs have a fallback TTL of 15 minutes.
Do not print ticket data or dump Secret objects as part of validation.

Before opening a Yocto pool, render and check the chart in its intended userns
or Kata mode. Confirm that the controller, trusted phases, and executor are
bound to the intended image digests, that the namespace policies are active,
and that the build phase cannot mount `/job`, `/ticket`, or a PVC or use an
unapproved image. Helm checks do not prove that the target runtime enforces
isolation or that the network plugin enforces the storage-only rule.

Run a disposable Scarthgap build through resolve, plan, and fetch on an eligible
preparation worker and verify that the Kubernetes worker runs only the build.
Check that there is one Job per attempt, with the documented phase order and
mount permissions, and that the successful artifacts and per-unit logs are
visible through UBS. Repeat with a deliberately failing recipe and an
independent successful target; verify that the per-unit results distinguish
them rather than reporting every target as failed. Try cancellation and
eviction and verify that neither publishes a successful result and that the
Job and its companion objects are removed. Check that a mismatched executor,
unmet isolation, or absent preparation offer cannot dispatch the wrong work
to the Kubernetes controller.

See the [per-build Pod acceptance harness](../../../../crates/ubs-qa/e2e/README.md#per-build-pod-acceptance-k3s)
for a disposable K3s lifecycle run and the Kata validation procedure.

For RPM acceptance, seed the reviewed Leap patch and file-attributes fixtures
in a disposable project routed exclusively to the native worker. Set
`UBS_NATIVE_POD_API`, `UBS_NATIVE_POD_PROJECT`, `UBS_NATIVE_POD_REPOSITORY`,
`UBS_NATIVE_POD_WORKER` and `UBS_NATIVE_POD_RUNTIME` (`userns` or `kata`).
On the test host, make Docker and the pinned Leap inspection image available
for offline RPM installation. From the repository root:

```sh
bash crates/ubs-builder/tests/fixtures/leap_patch/prepare.sh /tmp/ubs-leap-patch
export UBS_LEAP_PATCH_FIXTURE=/tmp/ubs-leap-patch

cargo build --locked -p ubs-cli --bin ubsc
export UBS_NATIVE_POD_UBSC="$PWD/target/debug/ubsc"
"$UBS_NATIVE_POD_UBSC" -A "$UBS_NATIVE_POD_API" login

cargo test --locked -p ubs-worker --test native_pod -- \
  --ignored --exact real_native_pod_builds_and_installs_rpm --nocapture
```

If Cargo uses a custom target directory, point `UBS_NATIVE_POD_UBSC` at the
actual UBS Rust binary. An absolute path or an explicit relative path such
as `./target/debug/ubsc` is required; the test does not search `PATH` or use
the upstream Python `osc`. Before contacting the pilot API, it checks that the
selected binary advertises UBS's `login` and `yocto` commands. Use only a
trusted build of `ubs-cli`; this check does not authenticate the binary.

The acceptance test rebuilds `patch` twice and the file-attributes package once,
checks each new build history entry and native worker log marker, and downloads
and installs the resulting RPMs to verify patch application and file attributes.

Drain the pool and wait for builds to exit before updating the
isolation contract or uninstalling. Keep the dedicated namespace,
the admission policies and the storage-only NetworkPolicy active until
the controller and all build Pods and Jobs have stopped. Back up the
claim if the controller state is needed after uninstall.
