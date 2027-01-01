# Physical-host provider QA (UBS-765)

Use an authorized, disposable **x86_64 physical worker host** with cgroup v2,
`/dev/kvm` and `/dev/vhost-vsock`. Do not use kind, a Kubernetes worker,
an imported `kernel-obs-build`, a prebuilt `kernel-ubs`, or a host-installed
boot kernel/initrd. The UBS control plane and its storage can be on an existing
disposable deployment; this is not a control-plane installer. No guest,
container or worker from another run may share these pools or workspaces.
Use matching, reviewed binaries, configs and checked-out deployment files.

From the repository root, as an unprivileged user:

```sh
export UBS_QA_PROVIDER_LAB=/absolute/private/lab
UBS_QA_PROVIDER_REPORT=/absolute/new/bootstrap-report \
  bash crates/ubs-qa/e2e/provider.sh bootstrap
UBS_QA_PROVIDER_REPORT=/absolute/new/local-report \
  bash crates/ubs-qa/e2e/provider.sh local
```

The lab directory must have mode `0700`. Keep config and input files private
and read-only to the runner. Both `bootstrap.json` and `local.json` use these
keys:

| Key | Value |
| --- | --- |
| `schema` | `1` (number) |
| `authorization` | `disposable-physical-host` |
| `ubsc`, `oscrc` | Absolute paths to executable `ubsc` and its private CLI config. The API identity needs read access; bootstrap also needs write access to the test `hello` source and rebuild endpoint. |
| `api` | HTTPS XML API origin, no path, user info, query or token. |
| `timeout` | Positive seconds as a JSON string; allow sufficient time for seeding, publication, and a full RPM build (e.g. `"3600"`). |

Install Bash, `jq`, `xmllint`, Python 3, RPM tools, `cpio`, `lsinitrd`, GNU
coreutils and systemd tools. Bootstrap also uses `psql` and `curl`.

## Bootstrap configuration

Use the [rootless Podman RPM deployment](../../../deploy/worker/README.md#rootless-podman-rpm-worker)
and the [native KVM deployment](../../../deploy/staging/README.md#connect-an-external-worker)
on this same host. Configure `ubs-worker-podman@<account>.service` and
`ubs-worker@staging.service` with independent identities, caches, state,
budgets and one slot each. Qualify the immutable Podman RPM tooling image
in advance; it must contain tooling only, not build inputs or boot images.
Obtain grants for the separate pools and register the KVM worker once so
the seed can select `staging-kvm`, then drain it. Begin with both units
installed and stopped and no bootstrap or hello jobs. Keep terminal job
records for the entire run. Do not run any other seeder or reconciler.

Additional `bootstrap.json` keys (all strings):

| Key | Value |
| --- | --- |
| `podman_account`, `podman_worker`, `kvm_worker` | The dedicated nonroot system account and the two distinct, stable `worker.id` values. |
| `podman_pool` | Dedicated approved pool, distinct from `staging-kvm`. |
| `podman_workspace` | Canonical absolute Podman workspace root hashed by the worker for its owner label (`build.root_dir` followed by `/podman`). |
| `podman_image_sha256` | SHA-256 component of the resolved Podman **image ID**, not the registry manifest digest. |
| `db_service_file` | Absolute path to the libpq service file with section `[ubs-provider-qa]`. Use a read-only DB role with `SELECT` on `projects`, `repositories`, `packages`, `resource_policies`, `workers` and `build_jobs`. Configure TLS and use a separate protected libpq password file if needed; never put credentials in commands or evidence. |
| `download` | Credential-free HTTPS public RPM directory, e.g. `https://download.example.invalid/repositories/UBS:/Bootstrap/standard/x86_64`, without a trailing slash. This is not an authenticated build API path. |
| `upstream_a` | Absolute path to the unmodified SLFO `kernel-default` RPM in the checked-in `deploy/staging/seed/base.lock`. |
| `upstream_b`, `upstream_b_sha256`, `upstream_b_origin` | Absolute path and reviewed SHA-256 of the **different** `kernel-default` RPM, and the `project/repository` that will serve it from the upper build path. Choose a new release and include any matching split dependency RPMs in the site's reviewed upstream lock. |

The driver checks the initial lock, bootstrap sources at the exact job
revision, expanded VM-free dependencies and object pin, the committed
worker and pool, live offline rootless Podman, and equality of the public
RPM and authenticated build output. It reuses `native-kvm.sh kernel-inventory`
to inspect/hash the two boot files; the kernel must also match the extracted
`vmlinuz` from the locked upstream `kernel-default`. It adds a release/run
marker to the real seeded `hello.spec` without replacing the build, drains
Podman, and runs Leap hello with native KVM. A second upstream pin must
automatically rebuild the unchanged bootstrap source and yield a different
published artifact; a fresh hello job must use it. Both committed A job
rows (including the complete frozen buildinfo and committed manifest digest)
are reread from the database after B and must be unchanged.

## Site hook

Install a reviewed executable named `bootstrap-lab` inside the private lab.
It runs the deployment commands and starts/stops site-specific observers;
it does not decide whether a scenario passed. The runner uses the public
APIs, database, and local `systemctl show` independently. Hook stdout and
stderr are not included in the report. The hook can log to a separate
private diagnostics directory; only export the capture files below.

| Invocation | Operation |
| --- | --- |
| `start BACKEND UNIT` | Run the documented `systemctl start UNIT` with only the necessary authorization. Start just that local systemd unit. |
| `stop BACKEND UNIT` | Run `systemctl stop UNIT` to drain it as documented. Return after it exits. The driver checks local PID/state, gateway worker status and leases. |
| `seed REPO_ROOT PODMAN_POOL` | Invoke `bash "$REPO_ROOT/deploy/staging/seed/seed.sh"` exactly as in [Seed over HTTPS](../../../deploy/staging/README.md#seed-over-https), with `UBS_SEED_BOOTSTRAP_POOL` set to the argument and the site's protected seed credential path and endpoint settings. Use the checked-in seed data and recipe, not a cached copy or pre-imported boot artifact. Bootstrap payload comes from the VM-free SLFO lock. The seeder may use a real control-plane namespace for signing setup; neither build pool is Kubernetes-backed. |
| `advance RPM SHA256 ORIGIN` | Follow [Verify publication, boot and pin changes](../../../deploy/staging/README.md#verify-publication-boot-and-pin-changes): verify the passed RPM's exact digest; import it and any reviewed companion inputs into the candidate layer and put that layer first on the bootstrap build path. Use the repository import in `seed.sh` (`PUT /build/PROJECT/REPO/x86_64/_repository/base.cpio`, cpio newc of the input RPMs) and update the bootstrap project `_meta` using `ubsc api -X PUT -f FILE /source/UBS:Bootstrap/_meta`. Preserve the SLFO fallback, VM-free config, the `kernel-ubs` source revision and Leap's KVM policy. Do not import `kernel-ubs`, edit result rows, or issue a manual bootstrap rebuild. |
| `observe-start LABEL DIR` | Start observers on **this** host before the target can launch. Return once armed, not when the build finishes. |
| `observe-stop LABEL DIR` | Stop and join observers; finish the files in `DIR`. Be idempotent for cleanup. Never create evidence from expected values or a prior run. |

Observe only the test service/cgroup or the local test build and record
unmodified journal JSON messages. For example, capture `journalctl -u
UNIT -o cat` from a cursor saved at `observe-start`; worker stderr uses
JSON under systemd. Do not include environment dumps, token headers,
private files, signing keys or guest protocol secrets.

* **`podman-a`, `podman-b`:** write `worker.jsonl` from the Podman unit.
  On the qualified account, capture `podman info --format json` as
  `podman-info.json`; take `podman inspect --type container CONTAINER` as
  `podman-inspect.json` while the service's labeled package container is
  running. At the same observation capture unmodified `ubsc api
  /build/_workerstatus` as `container-workerstatus.xml`. Keep the
  observation where that worker is building `UBS:Bootstrap/kernel-ubs`.
  Do not take the inspect from the qualification container.
* **`kvm-a`, `kvm-b`:** write `worker.jsonl` from the KVM unit. For the
  hello attempt's actual QEMU process, save `/proc/PID/cmdline` verbatim
  in `qemu.cmdline` (NUL separated), and `sha256sum` of `/proc/PID/fd/4`
  and `/proc/PID/fd/5` in `qemu-fd-4.sha256` and `qemu-fd-5.sha256`,
  respectively, one lowercase digest per file without a path. Open/read
  the two descriptors while that same process is alive; do not hash the
  expected files instead. A dedicated service cgroup and the worker's
  `ubs.run`/selection log let the observer distinguish hello from other
  seed packages. At `observe-stop`, `DIR/job.json` identifies the completed
  attempt: `id.attempt.committed_lease_id`. Keep private raw observations
  if the collector has to choose between candidates.
* **`local-kvm`:** save the same proc capture for `ubs.local=build` (not
  `install`) from the fresh local invocation. There is no KVM worker
  journal for this case. In both KVM cases, the driver verifies the raw
  direct-boot arguments and descriptor hashes, then requires the same
  run ID and expected `uname -r` in the actual recipe log from the guest.
  The guest log and verified RPM prove the build phase ran across the
  authenticated vsock runtime; a selection message or argv alone does not.

## Local CLI configuration

Use the [documented local build prerequisites](README.md#explicit-local-ubsc-and-offline-re-entry).
Set `UBS_LOCAL_PODMAN_ROOTS` to the dedicated size-capped filesystem,
`UBS_LOCAL_PODMAN_IMAGE` to the preloaded immutable tooling image reference,
and `UBS_LOCAL_PODMAN_RUNNER_SHA256` to the verified runner digest. Install
the runner next to `ubsc` or set `UBS_BUILDER_RUNNER` to its absolute path.
Use a separate `ubs-qa-*` project with an unmodified `hello` recipe,
`standard/x86_64`, and effective `any` policy. API credentials, the
checkout, caches, image and runner are not mounted as guest inputs.

Set `container_project` in `local.json` to that project. Set `boot_rpm` to
the absolute retained `kernel-ubs` binary RPM proven by bootstrap (original
filename), `boot_sha256` to its SHA-256, and `release` to its running release.
The current Leap hello must be the instrumented `kvm` build from bootstrap,
and the API must still select that RPM. The driver checks out the two
targets into separate working copies and runs `ubsc build --clean --root …`
with no backend flag for the container, then with `--backend kvm` for Leap.
Both use fresh roots; the result must contain the expected root registration
and an RPM whose hash matches the CLI's verified-output record.

## Cleanup and interpretation

Keep reports private; review/redact before sharing. Exit zero means the
selected live scenario's evidence checks passed, not that every provider
or format was exercised. A missing prerequisite or observation fails;
record cases not executed on an authorized host as **not run**.

The bootstrap driver stops each worker between phases and checks the
drain. Its exit handler attempts to stop its current observer and worker
on failure. Independently check both units are inactive, gateway workers
are gone, there are no outstanding leases, dangling labeled Podman
containers, QEMU processes, open handles or residual slot files. Preserve
the candidate and old boot RPM evidence before tearing down the disposable
projects, worker pool registrations and credentials per the deployment
guide. Never reset or weaken a shared instance to clean up. For local,
remove only the disposable roots listed in `default/root-path` and
`local-kvm/root-path` after verifying there are no live processes or mounts
for those paths. Retire Podman root trees as the owning user through
`podman unshare` if subordinate ownership prevents normal removal.
