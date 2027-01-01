# UBS service images

Build from the repository root with a running Docker daemon and Buildx, or
with Podman using Buildah 1.38 or newer. The service image examples target
Linux amd64, matching CI and GHCR. Cold builds need registry and package
repository access (Docker Hub, SUSE, Rust, plus npm for `webui`,
and openSUSE:Tools and Backports for `source-services`). Node.js 24 and pnpm 12.29.0 are installed
inside the asset build stage; no host Node.js, pnpm, or prebuilt frontend
assets are needed.

Pass `UBS_GIT_COMMIT` as a build argument: it must be the first 12
lowercase hexadecimal characters of the checkout's `HEAD`. Builds reject
a missing or malformed value. CI and the kind build script supply it
automatically; it identifies the commit, not uncommitted edits.

```sh
revision=$(git rev-parse HEAD)
git_commit=$(printf '%.12s' "$revision")
tag=dev-$git_commit
for target in admin backend publisher api mcp webui service-runner source-services planner; do
  image=${UBS_IMAGE_REGISTRY:?set image registry (see deploy/helm/ubs/values.yaml)}/ubs-$target:$tag
  docker buildx build --platform linux/amd64 --load -f deploy/container/Containerfile \
    --build-arg "UBS_GIT_COMMIT=$git_commit" --target "$target" -t "$image" .
  deploy/container/smoke.sh docker "$image" "ubs-$target"
done

podman build --platform linux/amd64 -f deploy/container/Containerfile --target admin \
  --build-arg "UBS_GIT_COMMIT=$git_commit" -t "localhost/ubs-admin:$tag" .
deploy/container/smoke.sh podman "localhost/ubs-admin:$tag" ubs-admin
```

Build and smoke-test the worker targets separately from the service images.
The `worker` target is published as a GHCR candidate; `pod-worker` is not
published by the Images workflow:

```sh
for target in worker pod-worker; do
  podman build -f deploy/container/Containerfile --target "$target" \
    --build-arg "UBS_GIT_COMMIT=$git_commit" -t "ubs-$target:$tag" .
  deploy/container/smoke.sh podman "ubs-$target:$tag" "ubs-$target"
done
```

Use `worker` for the native RPM/KVM DaemonSet on x86-64 or AArch64. The
worker needs `/dev/kvm`, `/dev/vhost-vsock`, and writable cgroup v2 CPU and
memory delegation. It uses project boot RPMs and does not mount host boot
files. Dedicated Yocto workers use their own
[host setup](../worker/README.md#yocto-workers-kvm-or-rootless-podman).

The `pod-worker` target runs native RPM, Debian `.dsc`, Arch, and Alpine
builds on the certified Kubernetes scratch platform.
It provides `/usr/local/bin/ubs-worker` for both the dedicated controller and
its build Jobs. Push it to the configured registry and set `podWorker.image.digest`
to the published manifest digest; do not deploy this target by mutable tag alone.
Neither target includes obs-build.

The Base images workflow checks the `source-services`
openSUSE:Tools and Backports pins daily at 03:47 Asia/Shanghai. It downloads
the pinned `noarch` and `x86_64` binary RPMs, source RPMs and repository
keys, and reports which files are unavailable or no longer match their
SHA-256 pins. Run the same check from the repository root:

```sh
bash deploy/container/rpm-pins.sh check
```

If a pin fails, verify the replacement RPM signatures with the trusted
repository key before updating the `source-services` inventory. The daily
check does not update pins or replace the build's RPM signature checks.

To load the Docker-built admin image and exercise the migration Job in a
restricted namespace, follow the [kind setup](../kind/README.md), then run:

```sh
deploy/kind/ubs-kind.sh load-image "$UBS_IMAGE_REGISTRY/ubs-admin:$tag"
deploy/kind/ubs-kind.sh image-smoke "$UBS_IMAGE_REGISTRY/ubs-admin:$tag"
```

To build and serve only the Web UI locally:

```sh
revision=$(git rev-parse HEAD)
docker buildx build --platform linux/amd64 --load -f deploy/container/Containerfile \
  --build-arg "UBS_GIT_COMMIT=$(printf '%.12s' "$revision")" \
  --target webui -t ubs-webui:dev .
bash deploy/container/smoke.sh docker ubs-webui:dev ubs-webui
docker run --rm -d --name ubs-webui-local \
  --read-only --cap-drop=ALL --security-opt=no-new-privileges \
  -p 127.0.0.1:8080:8080 ubs-webui:dev serve \
  --listen 0.0.0.0:8080 --admin-listen 0.0.0.0:9464 --root /usr/share/ubs/webui
curl -fsS -D - http://127.0.0.1:8080/project/show/x
asset=$(curl -fsS http://127.0.0.1:8080/ |
  sed -n 's|.*src="\(/assets/[^"]*\)".*|\1|p' | head -n 1)
test -n "$asset" && curl -fsSI "http://127.0.0.1:8080$asset"
docker stop ubs-webui-local
```

The deep link should serve the app's HTML with a `Content-Security-Policy`
header. The hashed asset should have `Cache-Control: public, max-age=31536000,
immutable`. For login, use a gateway that routes `/ui-api/` to `ubs-api` on
the same origin; `ubs-webui` only serves static content.

## Image contract

- Image names follow their binaries: `ubs-admin`, `ubs-backend`,
  `ubs-api`, `ubs-mcp`, `ubs-webui`, `ubs-service-runner`, `ubs-planner`, and `ubs-worker`.
  Entrypoints are `/usr/bin/ubs-<name>` with no default arguments. The
  migrate hook uses `admin`; backend role templates pass `imageName: backend`
  to the chart's image helper. The `ubs-publisher` image runs
  `/usr/bin/ubs-backend` with the `publisher` subcommand supplied by the
  chart. Only this backend variant adds `createrepo_c` and its runtime
  libraries.
- The `admin`, `backend`, `publisher`, `api`, `mcp`, `webui`, `service-runner`, `planner`, and
  `source-services` images declare numeric `USER 10001:10001` and contain
  no setuid files. They support a read-only root filesystem and dropped
  capabilities. Mount an `emptyDir` at `/tmp` in the workload if it
  requires temporary writes.
- The `worker` and `pod-worker` images run as UID 0 on `bci-base` and
  neither contains the obs-build executable or RPM. `worker` includes
  QEMU for KVM; guest boot artifacts come from verified project inputs. Run
  builds only on isolated nodes with the [worker chart settings](../helm/ubs/README.md#build-workers).
- The chart mounts configuration at `/etc/ubs/<component>.yaml`,
  credentials at `/etc/ubs/secrets/<name>/<key>`, and CA bundles at
  `/etc/ubs/ca/ca.crt` where required. None are baked into the image.
  `ubs-webui` is configured with CLI flags and serves its bundled assets
  from `/usr/share/ubs/webui`.
  `ubs-mcp` is configured with CLI flags; run `ubs-mcp --help` for the
  required API connection, TLS files, and public endpoint settings.
  Set `--resource` to the same external HTTPS resource URL as the API's `mcp.resource`,
  and `--issuer` to the API's `oidc.issuer`. `--api-origin` must point to the
  API's dedicated TLS listener, not its public or probes listener. Issue
  the MCP client certificate from the workload CA configured in
  `mcp.client_ca_file`; do not share that CA with unrelated workloads.
  The gateway must preserve the public `Host` and must not expose the
  internal TLS listener. Omitting the API's `mcp` section leaves that
  listener closed.
- Software licenses and third-party notices are in `/usr/share/licenses/ubs`.
  The MCP binary is distributed under Apache-2.0; its notice bundle
  includes the Apache-2.0 `rmcp` license. The OCI source and revision labels
  identify the corresponding UBS sources for published images.
  The Web UI image includes `THIRD-PARTY-NOTICES.txt` for its JS dependencies.
- The Yocto planner controller and its trusted transfer containers use the
  `planner` image. BitBake runs in a separate, digest-allowlisted executor.
- The source service controller uses the `service-runner` image. Its Jobs use a separate,
  digest-pinned `source-services` image with no default command or control-plane
  credentials. The five supported upstream programs are installed under
  `/usr/lib/obs/service`; the source-service launcher invokes only those five
  and discards raw program logs. Their licenses, verified RPM inventory and
  corresponding source are shipped under `/usr/share/licenses/ubs/source-services`
  and `/usr/share/ubs/source-services`. Layer synchronization uses
  `ubs-layer-fetch` and the distribution's `git-core` from the same image.
  SCM synchronization uses `ubs-scm-bridge`, the pinned upstream
  `obs_scm_bridge`, and Git LFS from this image.
  The image smoke test uses local HTTPS fixtures and requires `openssl` on the
  build host.
- CI adds the OCI `org.opencontainers.image.base.name` and `base.digest`
  labels from the `bci-micro` pin. Plain local builds omit these labels.

## Refreshing SUSE BCI pins

**Refresh BCI pins** runs every Monday at 03:00 Asia/Shanghai. It reads both
SUSE indexes anonymously, keeps the current tag, and opens or updates one PR
when a digest changes. If only one index was rebuilt, the other pin stays
unchanged. Review both pins and the image smoke checks before merging. The
image build rejects different glibc versions in the builder and runtime rootfs.
Dependabot still updates npm and GitHub Actions; its hosted proxy blocks the
SUSE Docker registry.

Repository owner setup:

1. In [GitHub App settings](https://github.com/settings/apps), create a private
   App with webhooks disabled. Grant repository permissions **Contents: Read and
   write** and **Pull requests: Read and write**. Install it on only
   this repository; do not give it a ruleset bypass or enable the repository's
   **Allow GitHub Actions to create and approve pull requests** setting.
2. Copy the App's **Client ID** and generate a private key from the App's
   settings. Under the repository's **Settings → Secrets and variables →
   Actions**, add repository secrets `BCI_REFRESH_APP_CLIENT_ID` (Client ID) and
   `BCI_REFRESH_APP_PRIVATE_KEY` (the complete PEM). Do not commit the key.
3. In **Actions → Refresh BCI pins**, run on `main` with **check-only** selected
   to verify registry reads and see the diff without App credentials. Clear
   **check-only** to allow PR creation when a pin actually changes.

The workflow reserves `automation/bci-pins` as an App-only branch and replaces
its commit when the proposed pins change. Do not put manual commits there.
Generated commits carry the App bot's matching sign-off, and App-created PRs
run the normal CI and review checks.

The weekly Base images workflow flags a pin only if it differs from the
registry's current index and more than 14 days have passed since the first
newer Linux amd64 version was built. Later rebuilds do not restart the
window, and other architectures do not affect it. The check fails if it
cannot determine a trustworthy build time from the SUSE BCI image labels.
Running `freshness` locally also requires `skopeo` to list the upstream
version tags. If an expected PR is missing, check the **Refresh BCI pins** run
for registry or App authentication errors. To refresh manually, run the same
index lookup and submit any changes in one PR:

```sh
bash deploy/container/bci-pins.sh refresh
bash deploy/container/bci-pins.sh labels
bash deploy/container/bci-pins.sh freshness 14
```

To add an image, include its binary in the build and add a final target named
after the binary suffix. Add the target to the image workflow and smoke-test it.
Install any component-specific runtime tools only in the image that uses them.

For `source-services` updates, use the approved openSUSE:Tools and Backports
repositories in [`repositories.tsv`](source-services/repositories.tsv).
Update [`rpms.tsv`](source-services/rpms.tsv) with the matching binary and
source RPM digests after checking signatures against the pinned project key.
Pin `noarch` packages where available and use `x86_64` for
architecture-specific packages. Treat key rotation as a separate trust
decision.

## GHCR publication

PRs and ordinary pushes to `main` do not publish images. The nightly
workflow builds `main` at 01:17 Beijing time (17:17 UTC the previous day)
and publishes service images as `<registry>/ubs-<name>:sha-<40-character-commit>`.
To publish on demand, select **Actions → Images → Run workflow**, choose
`main`, and leave `commit` blank to build the selected branch head. To
rebuild a particular revision, enter its full 40-character SHA from
`main`'s first-parent history. Nightly and manual `main` runs use the
same queue; a running build is not canceled by a new request.

A `vX.Y.Z` Git tag publishes `:X.Y.Z` when the Cargo and chart
application versions agree and none of the version tags already exists.
There is no `latest`. Each service image is published as an OCI index
containing one runnable Linux amd64 manifest, an SBOM, and build
provenance. The workflow summary records the index digest for deployment
with the [chart's image settings](../helm/ubs/README.md).

Nightly and manual `main` runs also publish the Linux amd64 `worker`
candidate as `<registry>/ubs-worker:sha-<40-character-commit>`, with
both its OCI index digest and Linux amd64 manifest digest recorded for
fixed-digest QA pulls. Choose another branch in **Run workflow** to
smoke-test all nine service targets without publishing them and to
publish a worker QA candidate. Only the upstream repository publishes
these development images. There are no new PR-number tags. The
architecture of published images does not change ARM support for OBS
build workloads.

After the first `main` publish, the repository owner must make the GHCR
packages public if they were created private. This enables anonymous pulls and
the release workflow's check for existing version tags.
