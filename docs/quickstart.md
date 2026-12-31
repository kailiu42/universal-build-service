# Build and install an RPM with UBS

This quickstart runs a local UBS prototype on Linux x86_64. You'll use `osc`
to build a spec-based RPM, inspect the result and log in the Web UI, and
install the signed RPM from the published repository.

> **Use a disposable local machine or VM, not a production or shared host
> or cluster.** The native RPM worker runs in the privileged `ubs-workers`
> namespace and builds inside KVM guests. Build only the trusted
> example sources. The cluster publishes HTTPS on loopback port `8443` and
> worker gRPC on loopback port `9443`; do not expose them beyond the host.

## Prerequisites

- [kind](https://kind.sigs.k8s.io/) 0.33+, Helm 4.3.3+, and kubectl 1.36+
  (within one minor of the Kubernetes version in
  [`versions.env`](../deploy/kind/versions.env)).
- A running local, rootful Docker engine with Buildx (recommended), or rootful Podman.
  To use Podman, `export KIND_EXPERIMENTAL_PROVIDER=podman` before running
  any kind commands and use the same provider throughout.
- Hardware virtualization available to the host (nested virtualization
  enabled when the host is a VM). The kind node must see `/dev/kvm` and
  `/dev/vhost-vsock`, and the worker needs writable cgroup v2 CPU and
  memory controllers. Make the devices available before creating the cluster.
- A trusted x86-64 `kernel-obs-build` RPM with a matching kernel and initrd
  verified to boot with virtio-vsock. For this example the initrd must
  provide `modprobe` and `mkfs.ext4` with their dependencies. Use a project
  boot RPM verified on the native KVM worker; the
  [inspected stock Leap RPM](../deploy/worker/kernel-obs-build-initrd.md)
  does not establish these prerequisites. The worker does not use host
  boot files.
- Bash, [rustup](https://rustup.rs/) and a host compiler/linker, OpenSSL, `jq`,
  curl 7.77+, `rpm` and `rpmkeys`, `cpio`, and `getent`.
- Internet access to pull images, download build dependencies, and fetch the
  locked Leap 16.0 RPMs. Allow free disk space for both the local build cache
  and the copies of the images and RPMs in kind. The first run must pull
  dependencies and build seven images; subsequent runs can reuse local caches.

On Ubuntu 24.04, install the host packages below in addition to rustup and
the three cluster tools. Make sure your user can run `docker info` directly.

```bash
sudo apt-get update
sudo apt-get install docker.io docker-buildx build-essential pkg-config libssl-dev \
  curl openssl jq rpm cpio
```

Start with no `ubs-dev` cluster or `deploy/kind/.state/` directory. The
compatibility harness uses the same cluster name and state directory as this
quickstart; don't run them at the same time.

The seven gateway names must resolve to IPv4 loopback (`127.0.0.1`) on the host.
Check them before starting:

```bash
for host in api build id worker storage download mcp; do
  getent ahostsv4 "$host.ubs.localhost"
done
```

If your resolver doesn't handle these `.localhost` subdomains, add this line
to `/etc/hosts`:

```text
127.0.0.1 api.ubs.localhost build.ubs.localhost id.ubs.localhost worker.ubs.localhost storage.ubs.localhost download.ubs.localhost mcp.ubs.localhost
```

Alternatively, set `export UBS_DEV_DOMAIN=ubs.test` for a new environment
and add the same seven names under `ubs.test` to `/etc/hosts`. Use your domain
in place of `ubs.localhost` in the browser links below. Changing the domain
of an existing cluster requires `down --purge`, which deletes its data and
local keys.

## Start UBS

Run the commands from the repository root in Bash:

```bash
cargo build --locked -p ubs-cli -p ubs-qa
boot_rpm=/absolute/path/to/your/kernel-obs-build.x86_64.rpm
deploy/kind/ubs-kind.sh quickstart "$boot_rpm"
```

The command builds and loads the local `ubs-*:quickstart` images, deploys
the API, Web UI, build and publication services, and worker, then seeds
`ubs-quickstart:base` with the verified Leap 16.0 build dependencies and
adds the supplied RPM to the project's `VMinstall` inputs. It
configures the instance's download URL and writes a credential-free
`deploy/kind/.state/oscrc` with the API URL and development CA.

Use `deploy/kind/ubs-kind.sh quickstart --skip-build "$boot_rpm"` to reuse
the seven local images when they match this checkout, for example after
resolving a deployment or import failure. Start with a fresh cluster if you
change the boot RPM, so the repository does not retain a competing version.

## Sign in as Alice

In a **private terminal**, run `deploy/kind/ubs-kind.sh creds` to view the
generated password for `alice`. Don't publish this output, the kubeconfig,
or files from `deploy/kind/.state/`.

Use this shell function for the remaining commands. It selects UBS's own
`ubsc` binary via a local `osc` wrapper and keeps token storage separate
from your regular `osc` configuration. By default `ubsc` uses the system keyring; the global
`--no-keyring` option uses a private token file under
`$XDG_STATE_HOME/osc/tokens` instead.

```bash
repo=$PWD
state=$repo/deploy/kind/.state
work=$repo/target/quickstart
qa=$repo/crates/ubs-qa/e2e
domain=$(<"$state/domain")

osc() {
  XDG_STATE_HOME="$work/osc-state" "$repo/target/debug/ubsc" \
    --config "$state/oscrc" --no-keyring "$@"
}

osc login
```

Import `deploy/kind/.state/ca.crt` as a trusted CA in a dedicated browser
profile for sign-in and the Web UI. Don't bypass certificate verification.
Open the device sign-in URL shown by `osc` in that profile, enter the displayed
code, sign in as `alice` in Keycloak and grant access to `ubs-cli`. Wait for
**Device Login Successful** before returning to `osc`. If you authorize the wrong
account, sign out of Keycloak in that browser and repeat with `osc login --force`.

### Configuring `ubsc` outside the quickstart

`ubsc` looks for configuration in this order:

1. `--config`
2. `UBSC_CONFIG`
3. `OSC_CONFIG` (the legacy override)
4. `${XDG_CONFIG_HOME:-$HOME/.config}/ubsc/config`
5. `${XDG_CONFIG_HOME:-$HOME/.config}/osc/oscrc`
6. `~/.oscrc`

The first supplied override wins: an empty value disables config loading,
and a nonempty path must point to a readable config file. Leading `~` is
expanded. Without an override, only missing files are skipped; unreadable
or invalid configs are errors. The legacy fallback is read-only: `ubsc`
does not create, copy, or rewrite config files.

To migrate manually, choose the legacy `oscrc` you want to keep using and
copy it to `${XDG_CONFIG_HOME:-$HOME/.config}/ubsc/config`, leaving the
legacy file in place for `osc`. Use a private directory (`0700`) and
config file (`0600`); if a native config already exists, merge the
settings manually rather than overwriting it. Unset `OSC_CONFIG` when
using the native config, and omit `--config` and unset `UBSC_CONFIG` if
you want the native default path to be selected.

## Submit the hello package

Create Alice's project with a `standard` repository that uses the seeded
build root:

```bash
osc meta prj home:alice -F - <<'XML'
<project name="home:alice">
  <title>Alice's UBS quickstart</title>
  <description>Local RPM build and publication example.</description>
  <person userid="alice" role="maintainer"/>
  <repository name="standard">
    <path project="ubs-quickstart:base" repository="standard"/>
    <arch>x86_64</arch>
  </repository>
</project>
XML
```

Keep the project's default VM isolation; the native RPM/KVM worker satisfies it.

Create a package and generate the project signing key:

```bash
osc meta pkg home:alice ubs-e2e-hello -F - <<'XML'
<package name="ubs-e2e-hello" project="home:alice">
  <title>UBS hello</title>
  <description>A small package for the quickstart.</description>
</package>
XML

osc api -X POST '/source/home:alice?cmd=createkey'
```

Check out the package and copy the
[hello fixture](../crates/ubs-qa/e2e/fixtures/hello/). Set version
`2.0` in the working copy, the version expected by both install scripts.
This leaves the fixture in the Git checkout unchanged.

```bash
osc checkout home:alice ubs-e2e-hello -o "$work/ubs-e2e-hello"
(
  set -e
  cd "$work/ubs-e2e-hello"
  cp "$qa"/fixtures/hello/* .
  sed -i 's/^Version:.*$/Version:        2.0/' ubs-e2e-hello.spec
  osc add hello.sh ubs-e2e-hello.spec
  osc commit -m "Add the hello package"
)
```

Check the build status and look for `succeeded` on `standard` / `x86_64`.
Repeat `results` if the build is still scheduled or running. Read the build
log after the worker starts:

```bash
osc results home:alice ubs-e2e-hello
osc buildlog home:alice ubs-e2e-hello standard x86_64
```

## Browse the build

In the browser profile that trusts the development CA, open the
[Web UI](https://build.ubs.localhost:8443/), choose **Log In**, and sign in
as `alice`. Then open:

- [Project monitor](https://build.ubs.localhost:8443/project/monitor/home:alice)
  for the build matrix and result.
- [Package overview](https://build.ubs.localhost:8443/package/show/home:alice/ubs-e2e-hello)
  for source files and build results.
- [Build log](https://build.ubs.localhost:8443/package/live_build_log/home:alice/ubs-e2e-hello/standard/x86_64)
  for the live output while the build is running, or the saved log afterward.
  When a log is available, the status badge in the monitor also links to it.

The Web UI can browse sources, revisions, build results and logs, and edit
metadata and project configuration where permitted. Use `osc` to submit
source files.

## Install the published RPM

A successful build can precede publication. Wait until the `standard` /
`x86_64` repository result has `code="published"`:

```bash
osc results --xml home:alice ubs-e2e-hello
```

Prepare the three inputs for the existing
[Leap and Fedora verification scripts](../crates/ubs-qa/e2e/container/).
The download path turns `home:alice` into `home:/alice`.

```bash
inputs=$work/install
mkdir -p "$inputs"
cp "$state/ca.crt" "$inputs/ca.crt"
osc api '/source/home:alice/_pubkey' > "$inputs/pubkey.asc"
download_host=download.$domain
repository_url="https://$download_host:8443/repositories/home:/alice/standard"
printf '%s\n' "$repository_url" > "$inputs/repository.url"
```

Run the scripts in disposable containers using the images pinned in
[`images.toml`](../crates/ubs-qa/e2e/images.toml). The containers use
host networking to reach the loopback HTTPS port. The scripts verify the RPM
and repository signatures and check the installed program. Both commands
should print `Hello from UBS 2.0`.

```bash
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}

verify_install() {
  local distro=$1 script=$2 image
  image=$(sed -n "s/^$distro = \"\\(.*\\)\"$/\\1/p" "$qa/images.toml")
  "$engine" run --rm --network host --add-host "$download_host:127.0.0.1" \
    --mount "type=bind,source=$inputs,target=/input,readonly" \
    --mount "type=bind,source=$qa/container/$script,target=/verify.sh,readonly" \
    "$image" /bin/sh -c '/bin/sh /verify.sh && ubs-e2e-hello'
}

verify_install leap verify-zypper.sh
verify_install fedora verify-dnf.sh
```

## Clean up

Sign out before destroying the cluster. `down --purge` deletes the cluster,
its volumes, and its local credentials and keys. Remove the seven image tags
and the quickstart working files, including the isolated token store:

```bash
osc logout
deploy/kind/ubs-kind.sh down --purge
engine=${KIND_EXPERIMENTAL_PROVIDER:-docker}
prefix=
if [ "$engine" = podman ]; then
  prefix=localhost/
fi
for target in admin backend api webui mcp publisher worker; do
  "$engine" image rm "${prefix}ubs-$target:quickstart"
done
rm -rf -- "$repo/target/quickstart"
```

Remove the development CA from the dedicated browser profile (or delete the
profile) and remove any `/etc/hosts` entries you added for this cluster.

## Troubleshoot

- **Startup or rollout:** Run `deploy/kind/ubs-kind.sh status` and
  `deploy/kind/ubs-kind.sh check`. Inspect failing Pods and recent events
  using the isolated kubeconfig:

  ```bash
  (
    export KUBECONFIG="$state/kubeconfig"
    for ns in kube-system cnpg-system ubs-deps ubs ubs-workers; do
      kubectl -n "$ns" get pods,events
    done
    kubectl -n ubs get deployments,statefulsets
    kubectl -n ubs-workers rollout status daemonset/ubs-worker --timeout=30s
  )
  ```

  If startup failed before you set `state`, use
  `state="$PWD/deploy/kind/.state"` from the repository root.
- **Build stays `scheduled`:** Check `osc results --xml home:alice
  ubs-e2e-hello` for a `details` message about worker availability or
  policy requirements. Check worker readiness; do not change isolation to
  recover an unavailable KVM worker.
- **Build fails with `ProjectBoot`:** Check that the selected project boot
  RPM matches x86-64, is tagged `vminstall="1"` in the buildinfo, and supplies
  the kernel, initrd, virtio-vsock and required early boot tools.
- **Build stays `unresolvable`:** Inspect the package status details and
  check that Alice's `standard` repository links to `ubs-quickstart:base`
  with the correct architecture. The base binary listing should contain the
  RPMs in the [build-root lock](../crates/ubs-qa/e2e/fixtures/base/rpms.lock):

  ```bash
  osc results --xml home:alice ubs-e2e-hello
  osc meta prj home:alice
  osc api '/build/ubs-quickstart:base/standard/x86_64/_repository'
  ```

  If the listing is incomplete, rerun `quickstart --skip-build "$boot_rpm"`
  to finish importing the build root.
- **A locked Leap RPM returns 404:** The error shows the final download URL.
  Check for the exact locked RPM on the default
  [openSUSE Leap 16.0 OSS CDN](https://downloadcontentcdn.opensuse.org/distribution/leap/16.0/repo/oss/).
  If you have a mirror with the exact locked RPMs, set
  `UBS_E2E_BASE_REPOSITORY` to its Leap OSS root URL (including the trailing
  `/`) when rerunning `quickstart`. Only if the RPM has been removed from the
  CDN, use
  [`refresh-base-lock.sh`](../crates/ubs-qa/e2e/scripts/refresh-base-lock.sh)
  to regenerate it and review the package and checksum changes. Don't bypass
  signature or checksum checks.
- **Installation cannot reach the repository:** Confirm the repository is
  `published`, the container maps `download.$domain` to loopback, and
  `repository.url`, `ca.crt` and `pubkey.asc` came from the same cluster.
