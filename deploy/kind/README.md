# UBS on kind

Use the [quickstart](../../docs/quickstart.md) to deploy the complete local
prototype, build a package with `ubsc`, and install the published RPM. Use the
commands below if you only need the dependencies or want to deploy individual
components.

This development cluster runs Traefik with Gateway API, single-instance
CloudNativePG, authenticated Valkey, Keycloak and the kind `standard`
local-path StorageClass. `up` by itself does not deploy UBS services.
Keycloak's development database and the node-local volumes are disposable.
Do not use this setup in production.

## Quickstart and local images

Run the following commands from the repository root:

```sh
deploy/kind/ubs-kind.sh quickstart "$boot_rpm"
# Reuse the seven ubs-*:quickstart images already built from this checkout:
deploy/kind/ubs-kind.sh quickstart --skip-build "$boot_rpm"
```

`quickstart` starts the cluster, builds and loads the local images, rolls out
UBS, MCP and the worker, and seeds the `ubs-quickstart:base` build root. It writes
`deploy/kind/.state/ubsc.conf` with the API URL and CA path, not credentials.
It uses a privileged native RPM/KVM worker. See the
[quickstart prerequisites](../../docs/quickstart.md#prerequisites) for
required host devices, cgroup delegation, and the trusted `kernel-ubs`
x86_64 RPM to pass as `boot_rpm`.

`build-images TAG [TARGET...]` only builds local images. With no targets
specified, it builds `admin`, `backend`, `api`, `webui`, `mcp`, `publisher` and
`worker`. To build only some targets, pass their names explicitly:

```sh
deploy/kind/ubs-kind.sh build-images dev-1 api webui
```

The images are tagged `ubs-<target>:TAG` (under `localhost/` with Podman).
The script uses Git to pass the first 12 characters of the checkout's `HEAD`
to the image build. Use `load-image` to load the images into an existing
cluster for a manual deployment.

## Start and inspect

Install kind 0.33+, Helm 4.3.3+, kubectl 1.36+ (within one minor of the
Kubernetes version in `versions.env`), OpenSSL, `jq`, curl 7.77+ and a
running Docker or Podman engine. For Podman, set
`KIND_EXPERIMENTAL_PROVIDER=podman` for every command; see
[kind's rootless setup](https://kind.sigs.k8s.io/docs/user/rootless/) if
running rootless. The first `up` pulls all the cluster images.

```sh
deploy/kind/ubs-kind.sh up
deploy/kind/ubs-kind.sh status
deploy/kind/ubs-kind.sh check
```

The cluster publishes HTTPS on loopback `:8443` and worker gRPC on
loopback `:9443`. The issuer is
`https://id.ubs.localhost:8443/realms/ubs`. Browser testing may require
trusting `deploy/kind/.state/ca.crt` in a dedicated development profile.
With curl, pass its path via `--cacert`; do not disable TLS verification.
If a host resolver cannot resolve `.localhost` subdomains, run
`UBS_DEV_DOMAIN=ubs.test deploy/kind/ubs-kind.sh up` for a new environment
and map `id`, `api`, `build`, `worker`, `storage`, and `download` under
`ubs.test` to `127.0.0.1` in the hosts file. The chosen domain is kept in
the local state; changing it requires `down --purge`.

Run `deploy/kind/ubs-kind.sh creds` in a private terminal to view the
generated test credentials. Use `alice` or `bob` to test user login and
`admin` for the UBS administrator group. `ubs-cli` is a public device
client. It can request an offline refresh token with the optional
`offline_access` scope. Keycloak also requires the matching realm role,
which is granted only to `admin`, `alice` and `bob`. `ubs-webui` uses
Authorization Code with PKCE S256;
`ubs-worker-default` and `ubs-ci` use client credentials. Do not publish
the output, the kubeconfig or any `.state/` files.

Rerun `deploy/kind/ubs-kind.sh up` after a realm change to restart
Keycloak and import the new settings. Sign in again with `ubsc` after
Keycloak restarts: its ephemeral database loses sessions, including
those needed to refresh offline tokens. Users and service accounts keep
their `sub` across restarts. If an older cluster has bindings to random
subjects, run `down --purge` and start over. This deletes cluster data
and local keys.

The script writes its own kubeconfig and never changes the current context
in your usual kubeconfig. To access dependencies from the host:

```sh
export KUBECONFIG="$PWD/deploy/kind/.state/kubeconfig"
kubectl -n ubs-deps port-forward svc/ubs-pg-rw 5432:5432
# In another terminal with the same kubeconfig:
kubectl -n ubs-deps port-forward svc/ubs-valkey 6379:6379
```

PostgreSQL requires its generated app credentials and CA. The chart uses the
passwordless URL `postgresql://ubs@ubs-pg-rw.ubs-deps.svc.cluster.local/ubs`
and reads the password and CA from the copied `ubs-pg-app` and `ubs-pg-ca`
Secrets. For local `psql` with `verify-full`, use the same Service DNS name
in `host`, the loopback address in `hostaddr`, and `ca.crt` from Secret
`ubs-pg-ca` as `sslrootcert`. Valkey uses a plaintext `redis://` connection
in kind only. It requires the generated password for the default user;
the chart reads it from the copied `ubs-valkey` Secret's `password` key.

## Deploy and try the browser UI

`up` creates Secrets for the browser session key, the dispatcher's Ed25519
key pair, and the signer's key encryption key (KEK), reusing the keys
from local state on later runs. Rerun `up` on an older development cluster
before deploying. Do not remove `.state/signer.kek` while keeping the
database: existing signing keys need the same KEK. After `up`, load images
([build instructions](../container/README.md)). The chart runs migrations
and creates the global development signing key if it does not exist.
For example, with local images tagged `dev-1`:

```sh
deploy/kind/ubs-kind.sh load-image ubs-admin:dev-1 ubs-api:dev-1 ubs-webui:dev-1 ubs-backend:dev-1
deploy/kind/ubs-kind.sh deploy \
  --set-string global.image.registry= \
  --set-string migrations.image.tag=dev-1 \
  --set-string api.image.tag=dev-1 \
  --set-string webui.image.tag=dev-1 \
  --set-string dispatcher.image.tag=dev-1 \
  --set-string signer.image.tag=dev-1

export KUBECONFIG="$PWD/deploy/kind/.state/kubeconfig"
kubectl -n ubs rollout status deployment/ubs-api --timeout=180s
kubectl -n ubs rollout status deployment/ubs-webui --timeout=180s
kubectl -n ubs rollout status deployment/ubs-dispatcher --timeout=180s
kubectl -n ubs rollout status deployment/ubs-signer --timeout=180s
```

Open `https://build.ubs.localhost:8443/` in a browser that trusts the
development CA. Choose **Log In**, sign in as `alice` or `bob`, then choose
**Log Out** from the user menu. Replace `ubs.localhost` if you chose a
different domain.

## Try MCP and rehearse rollback

`quickstart` enables MCP in `both` mode on the existing API hostname. For a
manual deployment, build and load the MCP and API images from the same checkout,
run `up`, and add `-f deploy/kind/values-mcp.yaml --set-string mcp.image.tag=dev-1`
to the `deploy` arguments. The base overlay leaves MCP disabled.

Trust `.state/ca.crt` and use `https://api.ubs.localhost:8443/mcp` or its
`/readonly` suffix. Both use that same resource audience and discovery at
`/.well-known/oauth-protected-resource/mcp`. The issuer is
`https://id.ubs.localhost:8443/realms/ubs`. Sign in to the Web UI first, then
use OAuth client `ubs-mcp-agent` (Authorization Code, PKCE S256, `scope=openid`,
callback `http://127.0.0.1:8765/callback`). Machine clients use `ubs-mcp-ci`
and the `UBS_MCP_CI_SECRET` shown by `creds` in a private terminal. Web UI
and `ubsc` access tokens cannot be used on either MCP endpoint.

Call `ubs_instance_read` with `{"action":"about"}` to try a tool. The API's
private TCP/8443 listener only admits MCP Pods with the workload certificates
that `up` provisions under `.state/mcp-tls/`. Do not use the Gateway CA for
this connection.

```sh
deploy/kind/ubs-kind.sh check
deploy/kind/ubs-kind.sh mcp-rollout-check
```

`check` verifies shared discovery, acceptance of the same audience, rejection
of the public API audience, calls across replicas, workload mTLS and early
SSE delivery. `mcp-rollout-check` withdraws write access, then disables MCP
and its private listener, and restores the original Helm revision. It checks
that Web UI login and the existing API still work. Use a development release
you can interrupt and do not deploy concurrently.

## Signer access to the Kubernetes API

The signer needs the Kubernetes API for TokenReview. In kind, the API server
uses `hostNetwork` and kindnet evaluates egress after Service DNAT. The
destination is the node IP and backend port, not the Service IP, and a
Pod selector does not match this traffic.

Before installing or upgrading the chart, `ubs-kind.sh deploy` reads the
`default/kubernetes` EndpointSlices and applies `ubs-kind-signer-kube-api`.
This policy allows signer and signer-key Pods to reach only the ready API
addresses (`/32` or `/128`) on their advertised ports, in addition to the
chart's PostgreSQL, Valkey and DNS rules. If node addresses change, run `deploy`
again with the same options. `ubs-kind.sh check` detects stale rules and
tests both API access and isolation from the kubelet port.

This policy is separate from the Helm release. Installing `values-dev.yaml`
directly skips it; `helm uninstall` leaves it in place until the cluster is
deleted with `down`. Production chart defaults are unchanged. The compat-qa
end-to-end environment uses this policy directly.

## Client IPs and anonymous quotas

The kind configuration pins `podSubnet` to `10.244.0.0/16`, and the API
trusts that same CIDR in `api.config.api.trusted_proxies`. NetworkPolicy
allows only Traefik to reach the API's HTTP port. Traefik discards incoming
`X-Forwarded-For` and forwards the client IP it sees. The API uses that IP
in audit logs and to enforce per-IP anonymous quotas.

Requests to the host's published loopback port still share the kind bridge
gateway IP after NAT. This includes requests through an SSH tunnel and
host-side end-to-end tests, so they share one anonymous quota. For a
separate source IP, send requests through the Gateway from an in-cluster
Pod or from a container started with `docker run --network kind` that
connects to the kind node IP on port `8443`. Keep the API hostname in the
HTTPS URL for routing and TLS verification.

## Smoke-test the admin image

After `up`, load a locally built admin image and use its exact tag:

```sh
deploy/kind/ubs-kind.sh load-image ubs-admin:dev-1
deploy/kind/ubs-kind.sh image-smoke ubs-admin:dev-1
```

You can also use a pullable reference such as
`registry.example.com:5000/team/ubs-admin:dev-1`, optionally pinned with
`@sha256:<digest>`. Use an explicit tag other than `latest`. The smoke
command checks that `--help` succeeds and prints usage in the restricted
`ubs` namespace, then applies just the rendered migration ConfigMap and Job.
It verifies that the migration container starts. The smoke test does not
configure a database or require migrations to succeed. The command removes
its own resources without installing or modifying a Helm release.

## Smoke-test storage shards

Enable the storage overlay after `up`. It starts one srcstore and one
repostore shard on separate `standard` PVCs. Repostore uses the signer
deployed by the development profile. Load `ubs-admin:dev-1` and
`ubs-backend:dev-1` first, or use the registry and tags for images built
with signing and storage support. Replace `ubs.localhost` in the origin
if the cluster was created with a different development domain.

```sh
deploy/kind/ubs-kind.sh load-image ubs-admin:dev-1 ubs-backend:dev-1
deploy/kind/ubs-kind.sh deploy -f deploy/kind/values-storage.yaml \
  --set-string global.image.registry= \
  --set api.enabled=false --set webui.enabled=false \
  --set-string migrations.image.tag=dev-1 \
  --set-string dispatcher.image.tag=dev-1 \
  --set-string signer.image.tag=dev-1 \
  --set-string srcstore.image.tag=dev-1 \
  --set-string repostore.image.tag=dev-1 \
  --set-string 'srcstore.shards[0].externalOrigin=https://storage.ubs.localhost:8443' \
  --set-string 'repostore.shards[0].externalOrigin=https://storage.ubs.localhost:8443'

export KUBECONFIG="$PWD/deploy/kind/.state/kubeconfig"
kubectl -n ubs rollout status statefulset/ubs-srcstore-main --timeout=180s
kubectl -n ubs rollout status statefulset/ubs-repostore-main --timeout=180s
kubectl -n ubs get pvc
kubectl -n ubs create serviceaccount ubs-storage-smoke
# Keep this running in a separate terminal using the same isolated kubeconfig.
kubectl -n ubs port-forward svc/ubs-srcstore-main 18080:8080
```

Both storage PVCs should be `Bound`. Check that the service rejects an
anonymous call and accepts an audience-bound token issued for the allowlisted
ServiceAccount. Pass the credential via stdin, not as a command-line argument.
Repeat against repostore by forwarding `svc/ubs-repostore-main` instead.

```sh
set -o pipefail
test "$(curl -sS -o /dev/null -w '%{http_code}' http://127.0.0.1:18080/v1/shard)" = 401
kubectl -n ubs create token ubs-storage-smoke --audience=ubs-storage --duration=10m |
  sed 's/.*/header = "Authorization: Bearer &"/' |
  curl --fail --silent --show-error --config - http://127.0.0.1:18080/v1/shard |
  jq -e '.name == "main" and .id > 0'
kubectl -n ubs delete serviceaccount ubs-storage-smoke
```

The storage overlay uses the dispatcher's public capability key, but does
not deploy a signer. This smoke test checks storage startup and internal
authentication, not builds or artifact signing.

## Deploy a development worker

After `up`, [build the worker image](../container/README.md) and load its
local tag. The worker runs in a separate privileged `ubs-workers`
namespace; the `ubs` namespace stays restricted. The command selects the
disposable kind node and projects the `ubs-worker-default` credential and
development CA. Kind uses the shared `ubs-api` audience, but the worker
token still needs the `ubs-worker` role; do not substitute the API or CI
credential. The worker ID is the node name and must be distinct at the
gateway. The node needs `/dev/kvm`, `/dev/vhost-vsock`, and writable cgroup
v2 CPU and memory controllers. The chart mounts a read-only RPM
profile declaring project boot for the KVM provider. Supply a compatible
boot RPM via the build project's `VMinstall` inputs, not as a host boot mount.

```sh
deploy/kind/ubs-kind.sh load-image ubs-worker:dev-1
deploy/kind/ubs-kind.sh deploy-worker --set-string worker.image.tag=dev-1

export KUBECONFIG="$PWD/deploy/kind/.state/kubeconfig"
kubectl -n ubs-workers logs daemonset/ubs-worker
```

The worker only becomes ready once it connects to a running WorkerGateway
(`https://worker.ubs.localhost:9443` with the default domain). Start the
dispatcher with `deploy` as shown above. To run builds, also configure the
build queue, storage shards and signer. Override `worker.config.gateway.url` and
`worker.config.storage.trusted_origins` if using different endpoints.
Use the same kind provider for all commands, and do not enable privileged
workloads on a shared cluster.

This worker runs RPM builds only and matches `execution_provider: kvm`
or the default `auto`. Use `kvm` for tests that specifically require
native KVM. If no worker matches the effective policy, the build remains
`scheduled`; read `details` in
`ubsc results --xml` for the reason. For a separate test of a certified
native Pod worker, use the [Pod worker guide](../helm/ubs/docs/k3s-pod-worker.md).

## Deploy and tear down

```sh
# Once the corresponding component templates and images exist, pass
# additional values or --set options to the Helm upgrade:
deploy/kind/ubs-kind.sh deploy
deploy/kind/ubs-kind.sh down --purge
```

Use a distinct non-`latest` tag with `IfNotPresent` and configure the chart
to reference that exact image name and tag. `down` removes the cluster and
its volumes; use `--purge` to also delete local credentials and CA. Repeated
`up` reuses both the cluster and the stored credentials. If a command
fails, run `status` and use the isolated kubeconfig to inspect the
`kube-system`, `cnpg-system`, and `ubs-deps` workloads, Gateway conditions,
and namespace events. `check` always exercises the dependencies, filesystem
operations, default-deny policy, `ubsc` device authorization and real PKCE
logins and token claims for `admin`, `alice` and `bob`. Before `deploy`,
it skips authenticated API checks. Once `ubs-api` is deployed, it also
checks that `/source` rejects anonymous requests and accepts all three
users, and that browser sessions grant Admin to `admin` but not `alice`.
It verifies that the API audit logs show the distinct IPs of two source
Pods, that forged forwarding headers do not change those IPs, and that
direct requests to the API from a non-Gateway Pod are blocked.
