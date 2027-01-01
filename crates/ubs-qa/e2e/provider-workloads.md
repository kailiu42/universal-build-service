# Live provider workloads

Run only on disposable infrastructure approved for these workloads. Keep the
report directory private and new for every invocation. Use the same tested UBS
revision for services, workers, and clients; record that deployed revision and
the digest-pinned images in the lab record. The harness never provisions an
alternative provider, invokes a synthetic build, or turns missing prerequisites
into a skip.

## RPM and Debian

Follow the [per-build Pod prerequisites](README.md#per-build-pod-acceptance-k3s),
including the four loopback hostnames, native Linux KVM, Docker/buildx, and the
reviewed user namespace K3s setup. Use a host where the existing VM fixture may
allocate its guests and ports. No shared backend or Kind substitute.

```sh
UBS_QA_PROVIDER_REPORT=/absolute/new/package-report \
  bash crates/ubs-qa/e2e/provider.sh packages
```

This uses `pod-worker.sh userns --scenario sizing`: it runs the actual RPM hello
fixture and the locked Debian `.dsc`/support/library/app fixtures, correlates their
public attempts with admitted Pod resources, and installs the downloaded archives
in pinned images with networking disabled. The existing sizing negatives also
run; they do not replace either successful package case. `packages/` holds the
runner's step statuses, Pod grants, install digests and scoped sizing evidence.
`packages/sizing/` holds redacted buildinfo and result XML, public logs, Debian
build manifest, binary artifacts and their names/digests. Capture also compares
the RPM served by the published repository with the installed RPM, and runs the
existing Debian signed-index and digest checks against the actual APT publication.
The parent runner tears down its VMs and does not export the private login or
port-forward files.

## Provision the Yocto lab

Follow [Build-only Yocto on K3s](../../../deploy/helm/ubs/docs/k3s-pod-worker.md#build-only-yocto).
Obtain the runtime/isolation signoff for the chosen userns or Kata pool. Use one
build-only controller, one slot, a dedicated build namespace, and a distinct
worker ID. Admit no other writers or jobs into this pool during capture. Keep
the normal admission and network policy in force. Provide an eligible preparation
worker for resolve, plan and fetch; the Kubernetes controller must execute only
the build and must use the pinned Scarthgap executor. Run the publisher and
serve these benign fixture publications through the HTTPS `download_url` in
`/configuration`; the download route must be readable without forwarding API
or UI credentials. Do not keep a persistent Job workspace or bind a cache
volume into the build container.

Use two disposable compositions on the same architecture/repository with an
isolated root cache trust domain (no ancestor or additional writers). Pin the
BitBake and OE-Core revisions, the QA layer revision, Scarthgap, machine
(e.g. `qemux86`) and distro (`poky`). Keep the source snapshots, config,
planner/worker versions and budgets fixed across both rebuilds. For example,
put the repo's `images/yocto-executor/tests/meta-ubs-test/recipes-test/leaf/ubs-deploy.bb`
recipe in the layer and add this `ubs-provider.bb` recipe in the same directory:

```bitbake
SUMMARY = "UBS provider acceptance artifact"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"
inherit deploy

do_deploy[depends] += "ubs-deploy:do_deploy"
do_deploy() {
    install -d "${DEPLOYDIR}"
    printf '%s\n' 'ubs provider fixture' > "${DEPLOYDIR}/ubs-provider.txt"
}
addtask deploy
```

Use `ubs-provider:deploy` as the ordinary composition's BitBake target, with OBS
unit `ubs-provider`. Its explicit rebuild forces `ubs-provider` but not
`ubs-deploy`, which supplies the cacheable work. Record the exact public filename
of its `ubs-provider.txt` artifact from the fixture publication (an API alias
can differ from the recipe's output path). Provision a settled installed plan
before the acceptance run. For the cold test, use a fresh isolated cachestore
volume/domain or have the operator retire only the sstate namespace of the
exclusive disposable domain while it is drained; leave its plan/download objects
and pinned source snapshots intact. Never clear a shared cache. If staging a
baseline build, clear that disposable domain's sstate **after** staging and
before the cold capture. The observer must verify emptiness, not assume it.

For cancellation, add a separate composition with one unit, `ubs-provider-hold`,
using target `ubs-provider-hold:deploy`. Copy the ordinary recipe under that name,
remove the `do_deploy[depends]` line, and add `sleep 120` (or a longer reviewed
hold) before `install` in `do_deploy`. It must publish normally when allowed to
finish; a build designed to fail is not a cancellation probe. Stage its own
settled plan (a stable baseline publication is allowed). Make the hold long
enough to observe the running native task and read the node/controller state
before it reaches transfer. Wait for the publisher to expose that baseline's
`build-manifest.json`. The healthy recovery rebuild uses the ordinary composition
on the same single-slot controller.

### Access and observer

Set these environment variables for both Yocto cases:

| Variable | Input |
| --- | --- |
| `UBS_QA_PROVIDER_DISPOSABLE` | `1` to authorize the scoped operations in the disposable lab. |
| `UBS_QA_PROVIDER_API` | HTTPS origin, no credentials, path or trailing slash. |
| `UBS_QA_PROVIDER_CA` | Optional trusted API CA file; defaults to system roots. |
| `UBS_QA_PROVIDER_KUBECONFIG` | Absolute private lab kubeconfig; read Jobs, Pods, Pod logs and named companion ConfigMaps/Secret metadata in the build namespace. |
| `UBS_QA_PROVIDER_NAMESPACE`, `UBS_QA_PROVIDER_OWNER` | Dedicated build namespace and `ubs.build/owner` value. |
| `UBS_QA_PROVIDER_WRITE_HEADER` | Absolute `0600` file with just `Authorization: Bearer …`, for an identity authorized to rebuild/abort and read the fixtures. |
| `UBS_QA_PROVIDER_UI_HEADER` | Absolute `0600` file with just a `Cookie: …` header for an authorized read-only UI session that can view both project build waves. |
| `UBS_QA_PROVIDER_YOCTO_PROJECT`, `UBS_QA_PROVIDER_YOCTO_UNIT` | Ordinary project, and `ubs-provider` for the example. |
| `UBS_QA_PROVIDER_REPOSITORY`, `UBS_QA_PROVIDER_ARCH` | Both fixture targets; defaults to `standard`, `x86_64`. |
| `UBS_QA_PROVIDER_CACHE_DOMAIN` | Positive ID of the isolated root cache domain. |
| `UBS_QA_PROVIDER_ARTIFACT` | Exact published filename of the ordinary recipe's deterministic artifact. |
| `UBS_QA_PROVIDER_LAB_PROBE` | Absolute path to the lab's reviewed, read-only executable described below. |
| `UBS_QA_PROVIDER_TIMEOUT` | Optional timeout in seconds per launch/settlement/cleanup phase, default 1800. |

Keep header files, kubeconfig, access to the cache store and probe credentials
outside evidence. Do not enable shell tracing. `kubectl`, `curl`, `jq`, Python
3 (stdlib only), `protoc`, the usual GNU shell utilities and Cargo must be
available. Provision the probe for the actual lab; it must take the arguments
below and return **one JSON object**. Failed or unauthorized observations must
exit nonzero, not produce an empty result. It must not read ticket Secrets,
export environments, modify resources, or synthesize observations.

* `cache DOMAIN`: read the domain's actual parent chain and count regular
  sstate objects in the cachestore namespace `objects/DOMAIN/sstate/` (not
  the Job volume or a node's local Pod cache). Return `domain_id` (number),
  `ancestor_ids` (array), `sstate_objects` (number). The harness checks the
  isolated domain before cold and after cold settlement.
* `attempt NODE POD_UID CONTAINER_ID JOB_ID ATTEMPT` (cancellation and recovery):
  from the named node's configured CRI endpoint (`k3s crictl` in a default K3s
  lab), match the exact sandbox by Kubernetes Pod UID and the build container
  by ID **including stopped containers** (`pods -o json`, `ps -a -o json`). Check
  that the container belongs to the matching sandbox. Check the actual kubelet
  root's `pods/POD_UID` and its `volumes/kubernetes.io~empty-dir/work` directory.
  On the trusted controller, inspect only directory names and attempt identity
  under the configured `build.root_dir` (`/var/lib/ubs-worker/roots` in Helm):
  identify the slot and any retiring directory by `job-identity.json`'s Job
  name `ubsb-<hex job>-<hex attempt>` and Pod UID. Track the initially observed
  directories until removed, even if the identity marker is removed first.
  Return `node`, `pod_uid`, `container_id` (with CRI scheme), `job_id`, `attempt`,
  `sandbox_present`, `container_present`, `pod_dir`, `work_dir`, `pod_dir_exists`,
  `work_dir_exists`, `controller_attempt_dirs` (absolute paths still present),
  `controller_uid`, `controller_container_id` (same controller incarnation as the
  attempt, from its Pod status) and `slots` (actual configured slot count).
  Do not use `kubectl exec` into a build Pod or infer filesystem cleanup from
  the disappearance of a Kubernetes API object.

### Run and review

```sh
UBS_QA_PROVIDER_REPORT=/absolute/new/yocto-report \
  bash crates/ubs-qa/e2e/provider.sh yocto

UBS_QA_PROVIDER_CANCEL_PROJECT=qa:provider:hold \
UBS_QA_PROVIDER_CANCEL_UNIT=ubs-provider-hold \
UBS_QA_PROVIDER_CANCEL_MARKER=ubs-provider-hold.bb:do_deploy \
UBS_QA_PROVIDER_REPORT=/absolute/new/cancel-report \
  bash crates/ubs-qa/e2e/provider.sh cancel
```

For `yocto`, `yocto/{cold,warm}/k8s.json` identifies the ordinary Job, the
owned Pod, its build init container and resources. `run.json` joins the Job to
the public wave and hashes the verified immutable build input from its ConfigMap:
exact BitBake request bytes (hashed separately), pinned snapshots, executor,
policies, cache trust scope and non-plan input refs. It excludes the plan ID and
plan blob ref, which necessarily change when a public rebuild opens a new plan
generation with new cache observations. The ConfigMap body is not archived.
The workspace ID is the owning Pod UID of the private `emptyDir` volumes, not the
common in-container path `/ubs/work`. `build.log` is the actual BitBake stream of
that Pod; cache replay inspects the native `Sstate summary` counters and actual
successful setscene restoration, not elapsed time or a prebuild cache lookup.
`result.xml`, `history.xml`, `public.log`, `binaries.xml`, and `publication.json`
are the public observations. The public artifact bytes are hashed and compared
with the HTTP ETags and listed sizes of the latest successful attempt. `artifact`
is the retained deterministic file checked independently by replay and compared
across both executions. `repository-publication.json` captures the matching
publisher manifest entry, including its attempt origin, and the harness hashes
the repository download against that artifact. `_buildinfo` is not supported
for Yocto; do not replace its public plan/wave observations with made-up package
buildinfo XML.

For `cancel`, retain the active wave, native task marker and scoped node/CRI
observation before abort, terminal attempt state with the cancel flag, absence
of its Job, Pod, companion objects, containers and directories, and the
subsequent successful normal run in `cancel/recovery/`. The before/after JSON
files are stable maps of public binary filename to byte SHA-256, not result
statuses. The script also compares publication mtimes and successful history
and the publisher's artifact origin through the healthy follow-up; unchanged
bytes alone do not establish that a cancelled attempt did not publish. A missing
or failed observation fails the case. Review the evidence for provenance and
remove sensitive fixture data before sharing anything beyond the lab; use only
benign recipes and public logs already reviewed for credential-free content.

On failure, the driver requests a best-effort scoped abort of the submitted
build. It does not force-delete cluster objects, the controller's state claim,
or the workspace directories. If observation or abort fails, stop dispatch
into the dedicated pool, reconcile only this test's Jobs/Pods and companions,
verify the CRI and controller directories are gone, and then dispose of the test
projects, credentials, namespace, and exclusive cachestore environment. Do not
reuse a lab with leftover work or export its credential-bearing diagnostics.
Offline replay is not a substitute for either live run.
