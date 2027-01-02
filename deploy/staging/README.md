# Deploy UBS Staging

Use Helm release `ubs` in the existing `ubs-staging` namespace. Use a
short-lived, namespace-scoped kubeconfig for bootstrap and troubleshooting;
normal releases run inside the cluster.

When moving an existing installation to WorkerGateway revision 6, suspend
nightly and follow the [execution provider cutover](../helm/ubs/README.md#cut-over-execution-provider-policy-and-workergateway-to-revision-6).
Drain and stop workers on all hosts before migrating the database and
upgrading the control plane.

For the unified Check rollout, drain queued and running Yocto build jobs before
upgrading an existing staging environment. Deploy the API, scheduler,
dispatcher, workers, executor, and Web UI together rather than mixing releases.
The database upgrade drops the former Yocto-only Check rules; recreate any
needed rules in standard project or package metadata. Old Yocto job snapshots
are not converted or eligible for retry.

## Cluster prerequisites

- Kubernetes 1.33+, Standard Gateway API CRDs (including v1 `GRPCRoute`),
  `restricted` Pod Security Admission, and the `longhorn-1r-del`
  StorageClass. The bundle peaks at 6.25/25.975 CPU cores and 9.375/28.25 GiB
  memory (requests/limits), with 130 GiB of PVCs. PostgreSQL, Valkey and
  Keycloak are single replicas. Back up both PostgreSQL databases and
  Valkey, and plan for maintenance downtime.
- TokenReview grants for `ubs-srcstore`, `ubs-repostore`, `ubs-scheduler`
  and `ubs-signer` in `ubs-staging`. Keep the release name; it is part of
  these identities and of the storage caller allowlists.
- The `infra-services/infra-ubs-staging-gateway` Gateway allows routes from
  this namespace and serves TLS for `ubs-stag.jcsmt.com` and
  `*.ubs-stag.jcsmt.com`. It overwrites `X-Forwarded-*` for Keycloak;
  restrict Keycloak TCP 8080 ingress to the Gateway and required
  same-namespace traffic, including seed requests. Its gRPC listener
  supports long-lived HTTP/2 streams to the dispatcher's h2c Service, and
  its storage listeners support long-running GET and 8 MiB PATCH bodies.
- MCP uses the API hostname and its existing Gateway TLS. Preserve
  `Authorization` and MCP headers and keep SSE buffering, retries and caching
  off on the MCP paths. Keep any edge timeout above the MCP service's 30s request
  budget; the route sets a 60s request timeout. In the external NetworkPolicies,
  allow Gateway → MCP TCP 8080, MCP → API TCP 8443, and required DNS. Restrict
  API TCP 8443 to MCP Pod traffic even if other same-namespace traffic is
  allowed. Neither API TCP 8443 nor MCP's admin port is a Gateway backend.
- NetworkPolicies allow DNS and the required app traffic, including API
  and dispatcher access to the public HTTPS issuer. The data services do
  not use TLS here. Restrict TCP 5432 to UBS and Keycloak and TCP 6379 to
  UBS; do not expose these Services publicly.
- The Staging chart enables component status with externally managed
  NetworkPolicies. Allow API Pods to reach srcstore, repostore, scheduler,
  dispatcher and signer Pods on TCP 9490, and repostore Pods on TCP 9491
  for the publisher sidecar. These unauthenticated listeners must be
  reachable only by the API Pods in `ubs-staging`, never by the Gateway
  or other namespaces. The chart does not create the policies.
- `values-staging.yaml` sets `ssl_mode: disable` for this plaintext
  PostgreSQL only; the chart default remains `verify-full`. With pools of
  6, the rollout budget is 185 connections, within the `max_connections=200`
  set in `postgresql.yaml`. Recheck that limit when changing replicas,
  scheduler architectures or pool sizes.
- The `ubs-staging-deployer` ServiceAccount has namespace permissions to
  manage chart resources, read and write Helm release Secrets, and watch
  workload readiness. For Pods labeled `app.kubernetes.io/name:
  ubs-staging-deployer`, permit DNS and direct Kubernetes API access.
  For direct external egress, permit only the approved HTTPS domains:
  `github.com`, `api.github.com`, `ghcr.io`, and
  `pkg-containers.githubusercontent.com` (TCP 443). Every UBS image listed
  in `deploy/container/check-image-tags.sh` must be public on GHCR.
  The bundle does not create these cluster-side policies, permissions, or
  the deployer ServiceAccount.
- Before running the clean deployer, verify the cluster policy in
  `services/ubs/06-deployer-egress.yaml` for the same deployer Pod selector:
  allow `downloadcontentcdn.opensuse.org:443` for Leap source RPMs and
  `api.opensuse.org:443` for Backports and SLFO binary RPMs, in addition to the
  existing GitHub/GHCR hosts, directly or through the optional
  [download proxy](#optional-download-proxy). The seed does not follow redirects.
  The existing `allow-same-namespace` policy permits the deployer to reach
  `ubs-api.ubs-staging.svc:8080` and the internal Keycloak Service. By
  default the seed fetches tokens from
  `http://keycloak-ubs-staging.ubs-staging.svc:8080/realms/ubs-staging`
  over cluster-local HTTP, not through the Gateway. Set `UBS_SEED_ISSUER`
  to a non-empty realm URL to override where the seed fetches tokens.
  Keycloak still issues tokens with the public HTTPS issuer
  `https://sso.ubs-stag.jcsmt.com/realms/ubs-staging`.

Save this non-secret overlay as `staging-site.yaml`. Keep the external
Secret references, issuer and Staging resource budget intact; the deployer
sets the images. Only grant `ubs-admins` membership to intended UBS
administrators. Keep `api.trusted_proxies` unset unless you have verified
proxy addresses and the policy preventing direct access to the API Service.
Do not override `database.config.database.*` here.
Set the final approved pesign allowlist before launching clean. This
example enables Leap only, the project whose pesign key the seed
initializes. Use `pesign.allowedPackages: []` if pesign is intentionally
disabled. See [Staging pesign](#staging-pesign) for the other approved
policy and the site prerequisites.

```yaml
pesign:
  externalTokenReview: true
  allowedPackages:
    - project: "openSUSE:Leap:16.0"
      package: kernel
api:
  config:
    oidc:
      global_roles: {admin: [ubs-admins]}
```

```sh
helm lint --strict deploy/helm/ubs -n ubs-staging \
  -f deploy/helm/ubs/values-staging.yaml -f staging-site.yaml
helm template ubs deploy/helm/ubs -n ubs-staging \
  -f deploy/helm/ubs/values-staging.yaml -f staging-site.yaml
```

## 1. Provision Secrets

Use your secret manager (for example, SealedSecrets), or create individual
Secrets from protected files with `kubectl -n ubs-staging create secret
generic NAME --from-file=KEY=FILE`. Do not put credentials in Helm values
or commit rendered Secret manifests.

| Secret | Key | Content |
| --- | --- | --- |
| `ubs-postgresql-admin` | `password` | PostgreSQL `postgres` password |
| `ubs-database` | `password` | PostgreSQL `ubs` password |
| `ubs-keycloak-database` | `password` | PostgreSQL `keycloak` password |
| `ubs-redis` | `password` | Valkey client and readiness probe password |
| `ubs-valkey-auth` | `users.acl` | Valkey ACL file, derived from the client password |
| `ubs-keycloak-admin` | `username`, `password` | Temporary Keycloak bootstrap administrator |
| `ubs-keycloak-test-users` | `admin-password`, `alice-password` | Operator-supplied passwords for the `ubs-staging` realm users |
| `ubs-oidc` | `client-secret` | Shared by Keycloak and UBS for `ubs-staging-webui` |
| `ubs-oidc-introspection` | `client-secret` | Shared by Keycloak and UBS for `ubs-staging-introspection` |
| `ubs-staging-worker-oidc` | `client-secret` | Shared by Keycloak and trusted Staging workers using `ubs-worker-staging-primary`; not for API use |
| `ubs-staging-seed-oidc` | `client-secret` | Shared by Keycloak and the clean Job's `ubs-staging-seed` client |
| `ubs-api-session` | `keys` | Base64 of 32 random bytes per line, newest key first |
| `ubs-signer-kek` | `kek` | Base64 of 32 random bytes; back it up with the database |
| `ubs-capability-private` | `private.pem` | Dispatcher Ed25519 PKCS#8 private key |
| `ubs-capability-public` | `public.pem` | Matching Ed25519 SPKI public key |

Create `ubs-keycloak-test-users` before applying `keycloak.yaml`, even on
an existing Staging install. Each password must be strong, unique to its
account and environment, and at least 16 characters drawn from
`A-Z a-z 0-9 . _ ~ + = @ % -`. Keycloak substitutes the values into the
realm JSON before parsing it, so do not include quotes, backslashes,
whitespace, or `${...}` expressions. Supply explicit operator-chosen
values from your secret manager; do not generate them in this script.

For manual provisioning, set `ADMIN_PASSWORD_FILE` and `ALICE_PASSWORD_FILE`
to the paths of two protected files. The example creates or updates a
manually managed Secret; do not use it on a Secret managed by a controller.
Run this before creating the other Secrets (Bash on a trusted workstation,
without tracing):

```bash
(
  set -euo pipefail
  export LC_ALL=C
  umask 077
  files=$(mktemp -d)
  trap 'rm -rf -- "$files"' EXIT
  prepare_password() {
    local password
    # Read the whole file; a successful read means a NUL was found.
    if [[ ! -f $1 || ! -r $1 ]] || IFS= read -r -d '' password < "$1"; then
      printf 'Expected a readable password file without NUL bytes for %s\n' "$2" >&2
      return 1
    fi
    password=${password%$'\n'}
    if [[ ! $password =~ ^[A-Za-z0-9._~+=@%-]{16,}$ ]]; then
      printf 'Invalid password format for %s\n' "$2" >&2
      return 1
    fi
    printf '%s' "$password" > "$files/$2"
  }
  prepare_password "${ADMIN_PASSWORD_FILE:?set the admin password file path}" admin-password
  prepare_password "${ALICE_PASSWORD_FILE:?set the alice password file path}" alice-password
  kubectl -n ubs-staging create secret generic ubs-keycloak-test-users \
    --dry-run=client -o yaml \
    --from-file="admin-password=$files/admin-password" \
    --from-file="alice-password=$files/alice-password" |
    kubectl -n ubs-staging apply --server-side --field-manager=ubs-staging-test-users -f -
)
```

Create the remaining Secrets for a fresh namespace:

```bash
(
  set -euo pipefail
  umask 077
  files=$(mktemp -d)
  trap 'rm -rf -- "$files"' EXIT
  secret() {
    kubectl -n ubs-staging create secret generic "$1" --from-file="$2=$3"
  }
  for name in ubs-postgresql-admin ubs-database ubs-keycloak-database ubs-redis \
      ubs-keycloak-admin ubs-oidc ubs-oidc-introspection ubs-staging-worker-oidc \
      ubs-staging-seed-oidc; do
    openssl rand -hex 32 | tr -d '\n' > "$files/$name"
  done
  for name in ubs-postgresql-admin ubs-database ubs-keycloak-database ubs-redis; do
    secret "$name" password "$files/$name"
  done
  for name in ubs-oidc ubs-oidc-introspection ubs-staging-worker-oidc ubs-staging-seed-oidc; do
    secret "$name" client-secret "$files/$name"
  done
  printf '%s' staging-bootstrap > "$files/admin-username"
  kubectl -n ubs-staging create secret generic ubs-keycloak-admin \
    --from-file="username=$files/admin-username" \
    --from-file="password=$files/ubs-keycloak-admin"
  hash=$(sha256sum < "$files/ubs-redis")
  printf 'user default reset on #%s ~* &* +@all -@admin -@dangerous\n' \
    "${hash%% *}" > "$files/users.acl"
  openssl rand -base64 32 > "$files/session"
  openssl rand -base64 32 > "$files/kek"
  openssl genpkey -algorithm ED25519 -out "$files/private.pem"
  openssl pkey -in "$files/private.pem" -pubout -out "$files/public.pem"
  secret ubs-valkey-auth users.acl "$files/users.acl"
  secret ubs-api-session keys "$files/session"
  secret ubs-signer-kek kek "$files/kek"
  secret ubs-capability-private private.pem "$files/private.pem"
  secret ubs-capability-public public.pem "$files/public.pem"
)
```

For database rotation, change the password on the existing server with
`psql` and `\password` before updating the matching Secret and restarting
clients. Changing a Secret alone does not update an initialized PVC. For
Valkey update the ACL and password together, then restart it and its
clients in a maintenance window. Follow the chart's
[session ring](../helm/ubs/README.md#browser-login) and
[capability key](../helm/ubs/README.md#worker-gateway) rotation procedures.
Do not replace an established signer KEK in place.

## 2. Maintain PostgreSQL and Valkey without wiping Staging

For a fresh installation, go to [section 4](#4-install-or-reset-staging);
the clean Job starts PostgreSQL, Valkey and Keycloak itself. Use the
commands below only for targeted maintenance of those services.

```sh
kubectl -n ubs-staging apply -f deploy/staging/postgresql.yaml -f deploy/staging/valkey.yaml
kubectl -n ubs-staging rollout status statefulset/ubs-postgresql --timeout=5m
kubectl -n ubs-staging rollout status statefulset/ubs-valkey --timeout=5m
```

To raise `max_connections` on an existing environment, use a maintenance
window because PostgreSQL restarts. Follow the
[deployment coordination procedure](#coordinate-deployments), then apply
`postgresql.yaml` and check the limit before releasing the chart:

```sh
kubectl -n ubs-staging apply -f deploy/staging/postgresql.yaml
kubectl -n ubs-staging rollout status statefulset/ubs-postgresql --timeout=5m
kubectl -n ubs-staging exec ubs-postgresql-0 -- sh -c \
  'PGPASSWORD="$(cat /run/secrets/ubs-database/password)" psql -X -h 127.0.0.1 -U ubs -d ubs -Atc "SHOW max_connections"'
```

The last command must print `200`. After the chart release succeeds,
remove any `database.config.database` overrides from `ubs-staging-site`
and restore the prior nightly suspension setting.

An initialized PostgreSQL PVC does not run the bootstrap again. If the
`keycloak` database does not exist, back up first and connect with
`kubectl -n ubs-staging exec -it ubs-postgresql-0 -- psql -X -W -U postgres -d ubs`.
Run the following outside a transaction and enter the password from
`ubs-keycloak-database` when prompted. If a previous attempt already
created the role, reuse it and synchronize its password instead.

```sql
CREATE ROLE keycloak LOGIN;
\password keycloak
CREATE DATABASE keycloak OWNER keycloak;
REVOKE CONNECT ON DATABASE keycloak FROM PUBLIC;
REVOKE CONNECT ON DATABASE ubs FROM PUBLIC;
```

## 3. Manage Keycloak

The clean Job starts Keycloak and imports the Staging realm from
`keycloak.yaml`. Provision both the test-user and seed-client Secrets
first. For targeted maintenance of an existing instance, use the
commands below. Keycloak uses `Recreate`, so applying the Deployment
stops the old Pod before starting the new one. A missing Secret or key
prevents the new Pod from starting; even with the Secrets in place, plan
for a short sign-in outage.

```sh
kubectl -n ubs-staging apply -f deploy/staging/keycloak.yaml
kubectl -n ubs-staging rollout status deployment/keycloak-ubs-staging --timeout=12m
curl -fsS https://sso.ubs-stag.jcsmt.com/realms/ubs-staging/.well-known/openid-configuration |
  jq -e '.issuer == "https://sso.ubs-stag.jcsmt.com/realms/ubs-staging"'
```

The first start imports realm `ubs-staging` into its own PostgreSQL
database, with no additional PVC. Sign in to UBS as `admin` or `alice`
using the corresponding Secret value; no manual user creation is needed.
`admin` belongs to `/ubs-admins` and gets UBS administrator privileges
through `api.config.oidc.global_roles` in `staging-site.yaml`. `alice`
belongs to `/ubs-users`. These are Staging realm users, not Keycloak
administrators in `master`.

| Client | Configuration |
| --- | --- |
| `ubs-staging-webui` | Confidential Authorization Code + PKCE S256. Callback: `https://ubs-stag.jcsmt.com/ui-api/v1/auth/callback`. Post-logout: `https://ubs-stag.jcsmt.com/`. Audiences: `ubs-api`, `ubs-staging-introspection`. Optional scope: `offline_access`. |
| `ubs-cli` | Public Device Authorization Grant only; no client secret. Audiences: `ubs-api`, `ubs-staging-introspection`. Optional scope: `offline_access`. |
| `ubs-staging-introspection` | Confidential token introspection; no login flows. |
| `ubs-worker-staging-primary` | Client credentials with audience `ubs-dispatcher` and service account role `ubs-worker` in `roles`. |
| `ubs-staging-seed` | Client credentials with audiences `ubs-api` and `ubs-staging-introspection`. Its service account belongs to `/ubs-admins` so it can import the repository and create the examples. No user login flows. |

The Gateway exposes only the Staging realm and shared login resources.
Manage Keycloak inside the Pod. After a clean deployment, provision a
permanent administrator and retire the bootstrap user again: the
previous Keycloak database and its users are gone. Replace the example
names and emails; enter passwords at the prompts, not on the command line.

```bash
kubectl -n ubs-staging exec -it deploy/keycloak-ubs-staging -- bash
umask 077
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
kc() { /opt/keycloak/bin/kcadm.sh "$@" --config "$work/kcadm.config"; }
kc config credentials --server http://127.0.0.1:8080 --realm master \
  --user "$KC_BOOTSTRAP_ADMIN_USERNAME"
kc create users -r master -s username=staging-idp-admin -s enabled=true \
  -s firstName=Staging -s lastName=Admin -s email=idp-admin@example.invalid
kc set-password -r master --username staging-idp-admin
kc add-roles -r master --uusername staging-idp-admin --rolename admin

# Sign in as the permanent administrator before deleting the bootstrap user.
kc config credentials --server http://127.0.0.1:8080 --realm master --user staging-idp-admin
kc get users -r master -q username="$KC_BOOTSTRAP_ADMIN_USERNAME" -q exact=true --fields id,username
kc delete 'users/<bootstrap-user-id>' -r master
exit
```

Invalidate the retired bootstrap password in your secret manager; keep the
referenced Secret and both keys present for Pod restarts. Keycloak only
uses them to bootstrap a new master realm.

### WebUI session lifetimes

Staging Keycloak SSO and UBS browser sessions both have a 7-day idle
timeout and a 30-day absolute lifetime. WebUI requests `offline_access`
so it can refresh even when the Keycloak SSO session is gone. Both
`admin` and `alice` have the `offline_access` realm role and can also
request offline tokens through `ubs-cli`. This role does not change
their UBS permissions.

Keycloak offline sessions expire after 30 days without a refresh and
have no absolute maximum. Signing out of WebUI is not a substitute for
revoking a Keycloak offline grant.

Startup import skips an existing realm. For an existing deployment,
have an authorized operator record the current realm session settings,
WebUI client scopes and test-user role mappings using the Pod-local
`kc` setup above. Update the four realm session settings in place to
match `keycloak.yaml`, add `offline_access` as an optional scope for
`ubs-staging-webui`, and add the `offline_access` realm role to `admin`
and `alice` if missing. Read back the settings, client scope and both
role mappings before deploying the updated API values. Keep the
existing database, user IDs and group memberships; do not run the clean
Job or recreate the realm. Sign in again to get the new session limits
and offline token; existing browser sessions are not upgraded.

Verify fresh sign-ins for both users and check their WebUI offline
sessions in Keycloak. Keep the database and session keys, restart the
Keycloak Pod, and wait for readiness and for the access token to expire.
Visit protected pages concurrently and verify that both sessions refresh
without another sign-in and keep their original identities and permissions.
Revoke the test grants and verify that the next refresh cannot renew
those sessions. Do not log tokens or cookies.

To roll back, deploy the prior API values, restore the recorded realm
settings and scope and role mappings, and revoke the offline grants
issued during the rollout. List offline sessions by user and client
before revoking the affected grants: target `ubs-staging-webui` and
check `ubs-cli` separately, since the realm role applies to both.
Use Keycloak's user/client consent revocation to invalidate a grant
for that pair without signing out unrelated users or clients. Existing
browser sessions keep their original absolute deadline; users should
sign out and back in with the restored settings.

### Verify CLI sign-in after a clean deployment

Nightly upgrades do not update an existing Keycloak realm. If the realm
predates the `ubs-cli` client, follow the [clean deployment procedure](#start-and-verify-the-clean-deployment)
at a revision that includes the client. This resets Staging data; get
approval, back up data, and coordinate with other deployers first. Do not
unsuspend the clean CronJob.

Use UBS's `ubsc` binary from the checkout; no installation is required.
From the repository root, build it and set absolute paths so the examples
also work from a package working copy:

```sh
cargo build --locked -p ubs-cli
UBSC="$PWD/target/debug/ubsc"
OSCRC=/absolute/path/to/staging-oscrc
```

Save the following as `$OSCRC` in a private directory with file permissions
`0600`. The examples pass `--config` explicitly to select Staging ahead
of environment overrides and default config files. See the
[quickstart](../../docs/quickstart.md#configuring-ubsc-outside-the-quickstart)
for config precedence, read-only legacy fallback, and manual migration.

```ini
[general]
apiurl = https://api.ubs-stag.jcsmt.com

[https://api.ubs-stag.jcsmt.com]
oidc_issuer = https://sso.ubs-stag.jcsmt.com/realms/ubs-staging
```

The CLI defaults to client `ubs-cli` and scopes `openid offline_access`.
The realm import grants `offline_access` to both test users; `alice`
remains a non-admin member of `/ubs-users`.
Run `"$UBSC" --config "$OSCRC" login --force`, open the displayed verification
URL in a browser, and enter the displayed code if prompted. Sign in as
`alice` and approve the device. Wait for `ubsc` to report a successful login.

Use a test package writable by `alice`. Check it out with
`"$UBSC" --config "$OSCRC" checkout PROJECT PACKAGE`.
In the package working copy, make a test change and run the following commands.
Verify the returned source directory lists the revision reported by the commit.

```sh
"$UBSC" --config "$OSCRC" commit -m 'Verify Staging device login'
"$UBSC" --config "$OSCRC" api /source/PROJECT/PACKAGE
```

### Add missing test users to an existing realm

Startup import skips an existing realm. Provision the Secret, apply the
Deployment and wait for rollout as above. Open a Pod shell and define
`work` and `kc` as above, then sign in as `staging-idp-admin`. Run the
following with shell tracing disabled; the passwords go through stdin,
not command-line arguments.

```bash
kc config credentials --server http://127.0.0.1:8080 --realm master --user staging-idp-admin
printf '{
  "ifResourceExists": "SKIP",
  "users": [
    {
      "id": "5b0f2f0e-6f0b-4c0e-9d61-0a4f5b7c1e01",
      "username": "admin", "enabled": true, "emailVerified": true,
      "firstName": "Staging", "lastName": "Admin", "email": "staging-admin@example.invalid",
      "realmRoles": ["offline_access"],
      "groups": ["/ubs-admins"],
      "credentials": [{"type": "password", "temporary": false, "value": "%s"}]
    },
    {
      "id": "5b0f2f0e-6f0b-4c0e-9d61-0a4f5b7c1e02",
      "username": "alice", "enabled": true, "emailVerified": true,
      "firstName": "Staging", "lastName": "User", "email": "staging-alice@example.invalid",
      "realmRoles": ["offline_access"],
      "groups": ["/ubs-users"],
      "credentials": [{"type": "password", "temporary": false, "value": "%s"}]
    }
  ]
}\n' "$UBS_STAGING_ADMIN_PASSWORD" "$UBS_STAGING_ALICE_PASSWORD" |
  kc create partialImport -r ubs-staging -o -f -
```

`SKIP` preserves any same-name account. Before using one, confirm it is
the intended test account and verify its groups and `offline_access`
role against the list above (`kc get users/UUID/groups -r ubs-staging`
and `kc get users/UUID/role-mappings/realm -r ubs-staging`). Use its existing UUID for
password rotation; do not delete and recreate it, since UBS binds the
account to the Keycloak user ID.

### Add the seed client to an existing realm

Startup import does not change an existing realm. Use this procedure only
for separately authorized seed recovery on an existing installation, not
for routine nightlies or a clean deployment. If the Secret has not been
provisioned, generate its value with `openssl rand -hex 32` as in section 1,
provision the Secret, and roll out `keycloak.yaml`. Sign in to `kc` in the
Keycloak Pod as above and check whether the seed client already exists:

```bash
kc get clients -r ubs-staging -q clientId=ubs-staging-seed --fields id,clientId
```

Only if it is absent, create it with tracing disabled. The secret enters
`kcadm` through stdin, not as an argument.

```bash
set +x
if [[ ${UBS_SEED_SECRET:-} =~ ^[0-9a-f]{64}$ ]]; then
  printf '{
    "clientId": "ubs-staging-seed",
    "protocol": "openid-connect",
    "enabled": true,
    "publicClient": false,
    "secret": "%s",
    "standardFlowEnabled": false,
    "implicitFlowEnabled": false,
    "directAccessGrantsEnabled": false,
    "serviceAccountsEnabled": true,
    "defaultClientScopes": ["basic", "profile", "ubs-token"],
    "optionalClientScopes": []
  }\n' "$UBS_SEED_SECRET" | kc create clients -r ubs-staging -i -f -
else
  printf 'Missing or invalid bootstrap seed client secret.\n' >&2
fi
```

Look up the client, service account and group IDs; the group path must
be `/ubs-admins`. Substitute the IDs in the commands below:

```bash
kc get clients -r ubs-staging -q clientId=ubs-staging-seed --fields id,clientId
kc get 'clients/<client-id>/service-account-user' -r ubs-staging --fields id,username
kc get groups -r ubs-staging -q search=ubs-admins --fields id,name,path
kc update 'users/<service-account-id>/groups/<ubs-admins-group-id>' -r ubs-staging -n
kc get 'users/<service-account-id>/groups' -r ubs-staging --fields name,path
```

The migration hook pre-creates the local `admin` account for project
ownership without granting privileges. It does not modify an existing
local account. Before upgrading an existing release that predates this
hook, check the Keycloak `admin` UUID:
`kc get users -r ubs-staging -q username=admin -q exact=true --fields id,username`.
If the UUID differs from `5b0f2f0e-6f0b-4c0e-9d61-0a4f5b7c1e01`,
sign in to UBS as that user successfully before upgrading so the hook
preserves the existing binding.

### Rotate test user passwords

Update the matching keys in `ubs-keycloak-test-users` through the same
secret manager or file-based process, keeping the password format above.
Restart Keycloak and wait for rollout in a maintenance window. Updating
the Secret and restarting only refreshes the Pod environment; it does not
change an existing realm user's password.

```sh
kubectl -n ubs-staging rollout restart deployment/keycloak-ubs-staging
kubectl -n ubs-staging rollout status deployment/keycloak-ubs-staging --timeout=12m
```

Open the new Pod shell, set up `kc`, and sign in as `staging-idp-admin`
as above. Look up each user by exact name and use its returned UUID:

```bash
kc get users -r ubs-staging -q username=admin -q exact=true --fields id,username
kc get users -r ubs-staging -q username=alice -q exact=true --fields id,username
# Replace the UUID placeholders. Run the command for each rotated password.
printf '{"type":"password","temporary":false,"value":"%s"}\n' "$UBS_STAGING_ADMIN_PASSWORD" |
  kc update 'users/<admin-uuid>/reset-password' -r ubs-staging -n -f -
printf '{"type":"password","temporary":false,"value":"%s"}\n' "$UBS_STAGING_ALICE_PASSWORD" |
  kc update 'users/<alice-uuid>/reset-password' -r ubs-staging -n -f -
```

Verify sign-in with the new passwords at `https://ubs-stag.jcsmt.com`.

### Rotate client credentials

To rotate a client credential,
use `kc get clients -r ubs-staging -q clientId=CLIENT --fields id,clientId`
to find the UUID. In a maintenance window run `kc create
clients/UUID/client-secret -r ubs-staging > "$work/new-client-secret.json"`.
Transfer the new value through the secret manager, not terminal output or
CI logs. Update the matching Secret, restart affected API Pods or the
external Worker if applicable, and verify the corresponding flow.
Changing the realm ConfigMap or the Secret alone does not update existing
Keycloak client state.

For the seed client, finish any active clean Job before rotating and
coordinate with operators so no one starts a clean Job or targeted seed
recovery during the rotation. Verify the client credentials flow without
importing examples; do not launch a clean Job to test a rotation. Nightly
neither uses the seed Secret nor runs the import.

## 4. Install or reset Staging

**Full wipe.** The clean Job is for a fresh install or an explicitly
approved Staging reset, never for a routine release. It uninstalls UBS
and deletes the data PVCs `data-ubs-postgresql-0`, `data-ubs-valkey-0`,
`data-ubs-srcstore-main-0` and `data-ubs-repostore-main-0`. This erases
the UBS and Keycloak databases, Valkey data, stored sources and published
repositories, including existing projects, artifacts and signing state.
Keeping Helm history does not preserve any of this data. The site
ConfigMap, optional `ubs-staging-proxy` ConfigMap and existing Secrets,
including the signer KEK, are retained.

Get explicit approval for the wipe and reserve a maintenance window.
Coordinate with other operators and quiesce writers, including external
Workers. For an existing installation, take and verify restorable
backups of both PostgreSQL databases, Valkey, source and repository
storage, and the required Secrets and site configuration. Finish
backup and restore preparations before creating the Job; it can start
the wipe without another prompt.

### Check existing deployer permissions

Have an authorized operator with impersonation rights check the existing
namespace permissions. `can-i` does not grant access. The checks below
are for staging only; if required access is missing, stop and consult
the namespace owner. Do not add cluster-wide or wildcard grants, widen
Secret access, or change the ServiceAccount or network policy to bypass a
denial. Existing chart lifecycle, Helm release Secret and readiness
permissions still apply. The clean preflight also reads each required
Secret referenced by the rendered chart and data-service manifests; if
an approved site overlay references additional Secrets, check `get` on
those specific names.

```sh
can_i() {
  kubectl -n ubs-staging auth can-i --as=system:serviceaccount:ubs-staging:ubs-staging-deployer "$@"
}
can_i list jobs.batch
can_i get jobs.batch
can_i get configmaps/ubs-staging-deploy-lock
# Kubernetes authorizes creation at collection scope, not by resource name.
can_i create configmaps
can_i delete configmaps/ubs-staging-deploy-lock
can_i get cronjobs.batch/ubs-staging-deployer
can_i patch cronjobs.batch/ubs-staging-deployer
can_i get secrets/ubs-staging-seed-oidc
can_i create secrets
for secret in ubs-postgresql-admin ubs-database ubs-keycloak-database ubs-redis \
  ubs-valkey-auth ubs-keycloak-admin ubs-keycloak-test-users ubs-oidc \
  ubs-oidc-introspection ubs-api-session ubs-signer-kek \
  ubs-capability-private ubs-capability-public \
  ubs-api-mcp-listener ubs-mcp-api-client; do
  can_i get "secrets/$secret"
done

# Apply the data-service and identity-provider manifests and wait for rollout.
for resource in configmaps services statefulsets.apps deployments.apps httproutes.gateway.networking.k8s.io; do
  for verb in get create patch; do can_i "$verb" "$resource"; done
done
# Delete and wait only for the named workloads, hooks and data claims.
for resource in deployment.apps/keycloak-ubs-staging \
  statefulset.apps/ubs-postgresql statefulset.apps/ubs-valkey \
  job.batch/ubs-migrate job.batch/ubs-signer-key \
  persistentvolumeclaim/data-ubs-postgresql-0 persistentvolumeclaim/data-ubs-valkey-0 \
  persistentvolumeclaim/data-ubs-srcstore-main-0 persistentvolumeclaim/data-ubs-repostore-main-0; do
  for verb in get delete list watch; do can_i "$verb" "$resource"; done
done
```

### Install the Job templates

The OpenSSL-enabled deployer image ships `kubectl` v1.38; use the Jobs
with a Kubernetes API server within one minor version of that client.

Wait for the [nightly or manual Images run](#5-run-nightly-and-on-demand-releases)
to publish every image required by `deploy/staging/deployer-contract.json`
for a `main` commit with matching Staging manifests and seed. On an
existing installation, follow the [one-time bootstrap rollout](#roll-out-the-contract-aware-bootstrap)
instead of the commands below. Manage the existing `ubs-staging-site`
ConfigMap through the site configuration workflow. Preserve both keys:
`values.yaml` holds the Helm overlay, and `bootstrap-worker-pool` holds
the approved rootless Podman pool name (`staging-podman`), distinct from
`staging-kvm`.
Keep credentials out of this ConfigMap.

On first install, create `ubs-staging-site` and install both templates.
The base nightly manifest sets `spec.suspend: false`; to hold nightly
until after the initial clean installation, apply a local copy with
`spec.suspend: true` (`deployer-suspended.yaml` below). Keep the clean
CronJob suspended. Set `UBS_SEED_BOOTSTRAP_POOL=staging-podman` for the
physical-host Podman pool, or use another approved Podman pool from
[Prepare the Staging build pools](#prepare-the-staging-build-pools)
before creating the ConfigMap:

```sh
kubectl -n ubs-staging create configmap ubs-staging-site \
  --from-file=values.yaml=staging-site.yaml \
  --from-literal="bootstrap-worker-pool=${UBS_SEED_BOOTSTRAP_POOL:?}"
kubectl -n ubs-staging apply -f deployer-suspended.yaml \
  -f deploy/staging/clean-deploy-cronjob.yaml
```

### Roll out the contract-aware bootstrap

On an existing installation, update the shared bootstrap once, after
the image workflow has published **all** required images for a `main`
commit with the new contract. Confirm that this commit is within the
nightly candidate window and at or above the installed revision. This
rollout does not require a clean Job or changes to permissions, Secrets,
or site values.

1. Use [deployment coordination](#coordinate-deployments) to record the
   original nightly suspension setting, pause nightly, and bar manual
   Jobs and Helm work. Drain all active deployer Jobs and Pods, including
   manually created Jobs and pending or terminating Pods. Older Jobs may
   not use the shared lock or the current labels; identify them before
   proceeding. Applying the bootstrap does not stop an existing Job.
   Confirm no deploy lock remains; if necessary, follow
   [stale lock recovery](#recover-a-stale-deploy-lock) without resuming
   nightly during this rollout.
2. In a local copy of the updated `deploy/staging/deployer-cronjob.yaml`,
   set the nightly CronJob's `spec.suspend` to `true`. Check the local
   copy before applying: the unmodified manifest sets it to `false`
   and would resume scheduling during maintenance. Save the copy as
   `deployer-suspended.yaml` and apply both objects in it:

   ```sh
   kubectl -n ubs-staging apply -f deployer-suspended.yaml
   ```

   The clean template mounts the same `ubs-staging-deployer` ConfigMap.
   Apply the updated
   `deploy/staging/clean-deploy-cronjob.yaml` too, with its checked-in
   `spec.suspend: true`. Applying the template does not start a Job.
   Before a future clean Job, ensure `ubs-staging-site` has the approved
   `bootstrap-worker-pool` key. Verify the update:

   ```sh
   kubectl -n ubs-staging diff -f deployer-suspended.yaml
   kubectl -n ubs-staging get cronjob ubs-staging-deployer ubs-staging-clean-deploy \
     -o custom-columns='NAME:.metadata.name,SUSPENDED:.spec.suspend'
   ```

   Require no diff for the bootstrap ConfigMap and nightly CronJob, and
   require both CronJobs to report `true`. Do not unsuspend clean.
3. Restore the original nightly suspension setting as described under
   [deployment coordination](#coordinate-deployments). If nightly was
   already suspended, leave it suspended and observe its next approved
   scheduled run. Keep clean suspended and do not start a clean Job
   to verify the rollout.
4. Observe an ordinary Nightly run. Check its Job status and logs for a
   successful deploy, not a skip, and compare the reported commit with
   the live release's `api.image.tag`. Compare the live role repositories
   and digests with the contract and checker report. From a checkout of
   the reported commit, run
   `bash deploy/container/check-image-tags.sh "${UBS_IMAGE_REGISTRY#ghcr.io/}" "sha-$commit" --report-missing` (using `UBS_IMAGE_REGISTRY` / `image_registry` from `deploy/staging/deployer-cronjob.yaml`)
   with `commit` set to the full SHA. Expect one digest per target and
   no `missing` entries. Confirm the
   deploy lock is gone once the Job's Pods have stopped, and that no
   clean Job or Pod is live:

   ```sh
   kubectl -n ubs-staging get job JOB_NAME
   kubectl -n ubs-staging logs job/JOB_NAME
   helm -n ubs-staging get values ubs -o json | jq '.api.image.tag'
   helm -n ubs-staging get manifest ubs
   kubectl -n ubs-staging get configmap ubs-staging-deploy-lock --ignore-not-found
   kubectl -n ubs-staging get jobs,pods -l app.kubernetes.io/name=ubs-staging-deployer
   ```

   The lock lookup should print nothing and succeed. If the run fails
   or does not deploy, check [failure and recovery](#failure-and-recovery)
   before treating the rollout as verified.

### Optional download proxy

Both deployer CronJobs use direct egress by default. To route GitHub,
GHCR and openSUSE downloads through an approved HTTP proxy, allow the
deployer Pods to reach the proxy and restrict its upstream destinations
to the approved domains listed above. Keep Kubernetes API, UBS API and
Keycloak traffic direct.

Set `STAGING_HTTP_PROXY` and `STAGING_HTTPS_PROXY` to the operator-provided
proxy URLs and `STAGING_KUBERNETES_API_HOST` to the actual API host used
by the deployer (`KUBERNETES_SERVICE_HOST` for in-cluster config). Add
any other site-local endpoints the Jobs use, including an overridden
seed issuer if applicable.

```bash
bypass="kube-apiserver,${STAGING_KUBERNETES_API_HOST:?},ubs-api.ubs-staging.svc"
bypass+=",keycloak-ubs-staging.ubs-staging.svc,.svc,.svc.cluster.local,10.0.0.0/8,localhost,127.0.0.1"
kubectl -n ubs-staging create configmap ubs-staging-proxy \
  --from-literal="HTTP_PROXY=${STAGING_HTTP_PROXY:?}" \
  --from-literal="HTTPS_PROXY=${STAGING_HTTPS_PROXY:?}" \
  --from-literal="NO_PROXY=$bypass" \
  --dry-run=client -o yaml | kubectl -n ubs-staging apply -f -
```

Keep the explicit API host: CIDR matching differs across clients. The
Jobs derive missing lowercase keys for clients such as curl. If you
provide lowercase keys explicitly, use the same values as their
uppercase counterparts so clients agree on routing. The entire
ConfigMap is imported as environment variables: allow only trusted
operators to edit it, store only these proxy keys, and never put
credentials in it.

Updates take effect for newly started Pods only. To return to direct
egress, restore the direct egress rules first, then remove the ConfigMap
with `kubectl -n ubs-staging delete configmap ubs-staging-proxy`.

### Start and verify the clean deployment

**Never unsuspend `ubs-staging-clean-deploy`.** Its script refuses
controller-scheduled Jobs even if the template is accidentally enabled.
Record the current nightly
`spec.suspend` value before launching clean, so it can be restored if the
Job is interrupted. Prepare the
[two build pools](#prepare-the-staging-build-pools), set the final approved
[pesign allowlist](#staging-pesign) in the site overlay, and confirm
`ubs-staging-site` has `bootstrap-worker-pool` set to the approved
Podman pool name. The clean CronJob supplies it to the seed as
`UBS_SEED_BOOTSTRAP_POOL`. Do not start clean until the desired `main`
revision with the automatic seed and admin Bearer resource-policy
support has all required images and will be selected ahead of any
revision using the old seed. With the prerequisites and maintenance
approval above, launch it once by creating a manual Job:

```sh
kubectl -n ubs-staging create job clean-$(date +%s) --from=cronjob/ubs-staging-clean-deploy
```

Use the returned Job name to follow its logs (`kubectl -n ubs-staging
logs -f job/JOB_NAME`) and inspect its final status. It takes the shared
deploy lock and suspends nightly while working, then restores the prior
nightly suspension setting on normal exit. If a peer Job or lock was
already active, the new Job can exit successfully without deploying;
verify the log before treating `Complete` as a successful reset.

Before deleting data, the clean Job selects a revision with a valid
Staging deployer contract and every image it requires, then checks the
site values, manifests, required Secrets and seed files. The preflight
requires `bootstrap.xml`, `bootstrap.prjconf`, and the three local
recipe sources `kernel-ubs.spec`, `build-images.sh` and
`dracut.conf` from the selected checkout. It also validates the chosen
pesign policy and checks the probe permissions, not the keys in the
database it is about to replace. The Job then recreates
PostgreSQL, Valkey and Keycloak, then installs the chart from that commit
with images pinned by digest and, where required, by tag. Helm runs the
migration and signer key hooks and installs the final allowlist. After
Helm succeeds, the Job runs the
bundled seed from the same commit with no arguments. The seed configures
both project policies and initializes a missing Leap signing key before
importing Leap sources. Reconnect the approved workers once the new
services are ready; the seed retries while their pools register. A seed
failure leaves the installed release and any partial imports in place;
see [failure and recovery](#failure-and-recovery).

Complete the Keycloak administrator setup in [section 3](#3-manage-keycloak).
Check workload readiness and Gateway `Accepted` and
`ResolvedRefs` for HTTP and gRPC routes. Verify browser sign-in at
`ubs-stag.jcsmt.com`, XML API at `api.ubs-stag.jcsmt.com`, and downloads
under `download.ubs-stag.jcsmt.com/repositories/`. The `srcstore` and
`repostore` routes expose only Worker storage prefixes.

Open **Components** in the Web UI or request
`https://ubs-stag.jcsmt.com/ui-api/v1/components`. Verify that srcstore,
repostore, publisher, both scheduler architectures, dispatcher and signer
each report status, version, a 12-character commit and their crates.
If an instance is unreachable, check the API Pod's DNS and TCP 9490/9491
access under the cluster NetworkPolicies.

## 5. Run nightly and on-demand releases

**Images** and **Release packages** start nightly builds for `main` at
01:17 Beijing time (17:17 UTC the previous day). Ordinary pushes to `main`
do not publish images. To publish a ready candidate on demand, run
**Actions → Images → Run workflow** on `main`. Leave `commit` blank for
the branch head or supply a full first-parent commit SHA from `main`.
Physical-host workers and developers can download and verify the
[nightly binary packages](../release/README.md#nightly-builds);
the deployer does not wait for those packages.

`ubs-staging-deployer` is enabled by default and runs at 04:00 Beijing
time (`Asia/Shanghai`), 2 hours 43 minutes after the scheduled build
start. This is a build window, not a guarantee; deployment uses only a
complete image set. The clean CronJob remains suspended. The nightly
Job upgrades an existing release without wiping data or running the
seed. Helm can install the chart if the release is absent, but nightly
does not provision data services or initialize the
examples. A first installation validates the configured allowlist without
checking live project keys; upgrades of an existing release still probe
the keys and certificates required by any enabled list. Use the approved
clean procedure to bootstrap a fresh instance.
Reapplying the base nightly manifest enables the schedule, so do not
reapply it unchanged while holding a maintenance suspension. Update
site settings through `ubs-staging-site`. The chart references existing
Secrets; it does not recreate them. The nightly Job never mounts the
seed client credential or writes project signing state.

The cluster-side bootstrap controls scheduling, locking, the revision
window and installed-commit guard, and the Helm and clean safety checks.
The `deploy/staging/deployer-contract.json` in `main` versions the
required image targets, the Helm role-to-image mappings and pinning
modes, and the approved pesign allowlists and their probe projects.
Changes to those lists or mappings do not require reapplying the
bootstrap. Operators still select an approved policy in
`ubs-staging-site`; the selected revision must approve it.

Nightly verifies the installed commit (the deployment floor) against
all of `main`'s first-parent history, even if it is more than 20
commits behind. It then considers only the latest 20 first-parent
commits, newest first, and never deploys below that floor. For each
candidate the Job uses that SHA's contract and
`deploy/container/check-image-tags.sh` to check its own `sha-<commit>`
images. It renders and deploys the chart from the same SHA, not from a
different revision with a complete image set. The clean Job uses the
same candidate window and contract checks, without an installed floor
for its explicitly approved reset.

Commits without a contract are ineligible. If the search reaches an
installed commit without a contract, it stops; it does not use the old
bootstrap's image list or go below the floor. For candidates with a
contract, only confirmed missing images let the search continue to an
older candidate. An invalid contract, registry error, or invalid or
incomplete checker report stops the run. If the search finds no
eligible revision, the release is unchanged. If image publication missed
the window, wait for the in-progress image run or manually build current
`main`, then retry deployment once all required tags are ready. If the
installed SHA cannot be verified on `main`'s first-parent history, check
for a history rewrite or a manual deployment before resuming. Do not
edit the recorded SHA to bypass the guard.

### Staging pesign

Staging accepts exactly three effective `pesign.allowedPackages` policies:

- Disabled: `[]`. Use this to turn pesign off, including for rollback.
- Leap only: the single entry `openSUSE:Leap:16.0/kernel`.
- Leap and Verify: the full seven entries shown below.

The site overlay replaces the whole list; it does not append to the
chart's list. Set the desired list explicitly in `staging-site.yaml`.
Package identities match exactly, including the project and any
`:flavor` suffix. `kernel-source` does not authorize its flavors on its
own. Do not configure globs, partial Verify lists, or direct component
configuration or environment overrides.

`UBS:Bootstrap/kernel-ubs` does not belong in the allowlist. The seed
initializes Leap's missing project key, not the Verify project or its
key. Use Leap only for a clean installation that should sign the seeded
kernel. The seven-entry policy also authorizes Verify; provision its
project and key in a separate authorized operation before expecting
Verify builds to sign. Nightly upgrades require both keys and
certificates to be ready when the seven-entry policy is configured.

1. **Verify existing keys and certificates read-only.** Before enabling
   pesign on an existing release or extending its enabled list, use the
   probe from an approved Staging context. Run the first command for
   Leap-only operation and both commands for Leap and Verify:

   ```sh
   bash deploy/staging/seed/pesign-preflight.sh
   bash deploy/staging/seed/pesign-preflight.sh --verify
   ```

   Each standalone probe uses a short-lived Job with the deployed
   dispatcher image and database configuration; it does not need seed
   credentials, the signer KEK, dispatcher private keys, or an API
   token in the Pod. Require `ready` for each enabled project and
   record its public key fingerprint and certificate SHA-256.
   `missing-own-key` means there is no active project-owned key; a
   parent, global or retired key never satisfies the gate. Do not
   create a key just because `_pubkey` is missing or resolves to a
   parent. If Leap seed recovery is needed, use the separately authorized
   [seed-only procedure](#resume-a-partial-seed) rather than rotating the
   key or wiping Staging. `missing-certificate` requires the signer's
   certificate backfill for the existing key, not rotation. A probe
   error or ambiguous state blocks activation.
2. **Confirm external prerequisites.** Before activating an enabled
   allowlist, verify the cluster supplies
   TokenReview to the existing Staging service accounts listed under
   [Cluster prerequisites](#cluster-prerequisites), including
   `ubs-repostore` and `ubs-signer`. Keep `rbac.create: false`.
   The site opt-in acknowledges the existing grants; it does not
   create or expand them. An operator with impersonation rights can check:

   ```sh
   for component in srcstore repostore scheduler signer; do
     kubectl auth can-i create tokenreviews.authentication.k8s.io \
       --as="system:serviceaccount:ubs-staging:ubs-$component"
   done
   ```

   Require `yes` for each. Confirm a connected and eligible `x86_64`
   KVM Worker advertises the pesign capability from its supported RPM
   execution path. A generic runner or a manually asserted capability
   is not evidence of support.
3. **Set the final policy before deploying.** Use a `main` revision
   whose contract approves the desired list and that has the matching
   probe script and a complete image set. For a policy change on an
   existing release, first use
   [deployment coordination](#coordinate-deployments) to suspend and
   drain the deployer. Update `values.yaml` in the managed
   `ubs-staging-site` ConfigMap from `staging-site.yaml`, keeping
   `bootstrap-worker-pool` unchanged. For Leap only, include just
   the first entry:

   ```yaml
   pesign:
     externalTokenReview: true
     allowedPackages:
       - project: "openSUSE:Leap:16.0"
         package: kernel
       - project: "openSUSE:Leap:16.0:Verify"
         package: systemd
       - project: "openSUSE:Leap:16.0:Verify"
         package: kernel-source
       - project: "openSUSE:Leap:16.0:Verify"
         package: "kernel-source:kernel-default"
       - project: "openSUSE:Leap:16.0:Verify"
         package: "kernel-source:kernel-azure"
       - project: "openSUSE:Leap:16.0:Verify"
         package: "kernel-source:kernel-kvmsmall"
       - project: "openSUSE:Leap:16.0:Verify"
         package: "kernel-source:kernel-rt"
   ```

   For a fresh installation or approved reset, launch the single
   [manual clean Job](#start-and-verify-the-clean-deployment) with that
   policy. It does not check keys on the database it will recreate.
   For a policy change on an existing release, run the ordinary
   on-demand release, not clean.
   Do not reapply the nightly manifest or rotate keys during activation.
   The ordinary upgrade checks the rendered policy against the selected
   contract and probes the required projects using the pinned candidate
   dispatcher image and rendered configuration. An unapproved policy or
   any failed or non-ready probe stops the upgrade before Helm changes
   workloads.
4. **Confirm the live policy and builds.** Check the dispatcher
   ConfigMap's `ubs.io/pesign-allowed-packages` annotation and the
   dispatcher, repostore and signer configs for the exact chosen list.
   Verify a rebuilt Leap `kernel` publishes the expected PE artifacts
   signed by the Leap certificate. In seven-entry mode, rebuild Verify's
   `systemd`, `kernel-source:kernel-default`, `kernel-source:kernel-azure`,
   `kernel-source:kernel-kvmsmall` and `kernel-source:kernel-rt`.
   Confirm all five publish their expected signed PE artifacts and
   verify the signatures against the Verify certificate recorded above.
   Check that `kernel-source:kernel-obs-build`, `kmod:kmod-testsuite`
   and `leancrypto:kmp` are no longer blocked on the kernel outputs;
   do not add signing permissions for these downstream targets.
   Confirm an unlisted package still uses its normal build path and
   does not enter pesign.

The read-only probe uses existing namespace permissions to create, get,
list and watch Jobs, list Pods and read `pods/log`. The standalone probe
and the seed run by clean also read `deployment/ubs-dispatcher`; the
candidate probe creates a temporary Job-owned ConfigMap. Use
`pesign-preflight.sh --check-permissions` in the appropriate Staging
context to check the live probe permissions. Ensure the externally
managed network policy permits DNS and PostgreSQL from the probe Pod
(`app.kubernetes.io/component: pesign-preflight`), without enrolling it
in dispatcher Service endpoints. If these permissions or connectivity
are unavailable, leave the current policy unchanged and consult the
namespace owner; do not broaden RBAC or bypass a failed probe.

**Rollback:**

1. Keep the allowlist and keys unchanged while draining. Stop automated
   rebuilds and coordinate with other operators so no one re-enables
   or rebuilds the affected packages during rollback. For Verify,
   use `ubsc` and the [Staging config](#verify-cli-sign-in-after-a-clean-deployment)
   with an account authorized to edit the two source packages. Check their
   build results after editing:

   ```sh
   for package in systemd kernel-source; do
     "$UBSC" --config "$OSCRC" meta pkg -e openSUSE:Leap:16.0:Verify "$package"
     "$UBSC" --config "$OSCRC" api "/build/openSUSE:Leap:16.0:Verify/_result?package=$package"
   done
   ```

   If also retiring Leap pesign, do the same for `kernel` in
   `openSUSE:Leap:16.0`. Save the original package `<build>` flags and
   replace them with `<build><disable/></build>` for all repositories
   and architectures. This is the cancellation path: the scheduler
   may cancel already admitted attempts when it processes the flag.
   To let an existing build publish instead, wait for it to finish
   while the allowlist is still active, then disable the package.
   Confirm the scheduler reports `disabled` on every Staging target
   for the affected packages, including the affected kernel flavors.
   A paused deployment CronJob does not stop or drain build work.
2. With the affected packages still disabled, run the following read-only check
   from the Staging Kubernetes context. Repeat until it succeeds and
   returns **zero rows**. Use the listed exact identities for Verify;
   add `('openSUSE:Leap:16.0', 'kernel')` to `affected` if retiring Leap
   too, or use that row alone if disabling a Leap-only policy. The
   query checks all repositories and architectures, including the gap
   between first-round signing and KVM dispatch and any signing task
   that has not settled. If the command fails or work remains, keep
   the current policy; do not delete or edit database rows to clear
   the check.

   ```sh
   kubectl -n ubs-staging exec -i ubs-postgresql-0 -- sh -c \
     'PGPASSWORD="$(cat /run/secrets/ubs-database/password)" exec psql -X -v ON_ERROR_STOP=1 -h 127.0.0.1 -U ubs -d ubs' <<'SQL'
   BEGIN READ ONLY;
   WITH affected(project, package) AS (
       VALUES ('openSUSE:Leap:16.0:Verify', 'systemd'),
              ('openSUSE:Leap:16.0:Verify', 'kernel-source'),
              ('openSUSE:Leap:16.0:Verify', 'kernel-source:kernel-default'),
              ('openSUSE:Leap:16.0:Verify', 'kernel-source:kernel-azure'),
              ('openSUSE:Leap:16.0:Verify', 'kernel-source:kernel-kvmsmall'),
              ('openSUSE:Leap:16.0:Verify', 'kernel-source:kernel-rt')
   ), target_jobs AS (
       SELECT j.id, r.name AS repository, j.arch, j.state
       FROM build_jobs j
       JOIN repositories r ON r.id = j.repository_id
       JOIN projects p ON p.id = r.project_id
       JOIN affected a ON a.project = p.name AND a.package = j.package_name
       WHERE p.deleted_at IS NULL
   )
   SELECT id AS job_id, repository, arch, 'build' AS work, state
   FROM target_jobs WHERE state NOT IN ('done', 'cancelled', 'failed')
   UNION ALL
   SELECT j.id, j.repository, j.arch, 'follow-up', f.state
   FROM target_jobs j JOIN build_followups f ON f.job_id = j.id
   WHERE f.state = 'active'
   UNION ALL
   SELECT j.id, j.repository, j.arch, 'signing', s.state
   FROM target_jobs j JOIN sign_tasks s ON s.job_id = j.id
   WHERE s.state IN ('pending', 'running')
   ORDER BY job_id, work;
   COMMIT;
   SQL
   ```

3. Only after that check, restore the Leap-only list in the site
   overlay: `openSUSE:Leap:16.0/kernel` with
   `pesign.externalTokenReview: true`. Use `pesign.allowedPackages: []`
   if retiring Leap too. Run the ordinary release and wait for
   `deployment/ubs-dispatcher`, `statefulset/ubs-repostore-main` and
   `deployment/ubs-signer` to roll out. Inspect the mounted configs'
   ConfigMaps (`ubs-dispatcher-config`, `ubs-repostore-main-config`,
   `ubs-signer-config`) and the dispatcher annotation: verify only
   Leap remains authorized, or, for an empty list, that no runtime
   config contains a pesign policy and the signer no longer has a
   `pesign_service_account`. Leave the affected packages disabled
   until the operator deliberately restores their original build
   flags. Preserve keys, certificates, signing history, existing
   artifacts and external TokenReview grants. Do not run clean or roll
   back the database migration.

### Coordinate deployments

`Forbid` only serializes scheduled Jobs of the same CronJob. The two new
deployer Jobs also share a lock, but that lock is not used by manual Helm
commands or the old deployer. Before an on-demand release, a manual Helm
operation, or maintenance, agree on exclusive access with the other
operators. Record the prior nightly suspension setting, suspend nightly,
and check Jobs and Pods:

```sh
kubectl -n ubs-staging get cronjob ubs-staging-deployer -o jsonpath='{.spec.suspend}{"\n"}'
kubectl -n ubs-staging patch cronjob ubs-staging-deployer \
  --type merge -p '{"spec":{"suspend":true}}'
kubectl -n ubs-staging get jobs
kubectl -n ubs-staging get pods -l app.kubernetes.io/name=ubs-staging-deployer
```

Keep clean suspended and do not allow any other manual Jobs or Helm
operations during maintenance. Identify all release Jobs, including
manually named Jobs and Jobs whose Pods are still pending. Wait for
them to reach `Complete` or `Failed` and for their Pods to stop, including
any terminating Pods. For an on-demand **non-destructive** release,
create a uniquely named Job only after draining:

```sh
kubectl -n ubs-staging create job release-$(date +%s) --from=cronjob/ubs-staging-deployer
```

After checking the release and confirming nothing is still running,
restore nightly to its previous setting. If previously enabled:

```sh
kubectl -n ubs-staging patch cronjob ubs-staging-deployer \
  --type merge -p '{"spec":{"suspend":false}}'
```

### Failure and recovery

Check the Job logs and the release and data service status to identify
where a clean Job stopped. If it failed after deletion began, don't
assume the old data or a working release is still present. Keep deployment
activity paused while the operator assesses the outage and chooses a
backup restore or targeted repair. If Helm succeeded and the seed failed,
**do not rerun the full clean Job**. Preserve the installed release, PVCs
and partial imports; investigate and use separately authorized, targeted
[seed recovery](#resume-a-partial-seed) against that installation,
including when pool registration or publication times out. Nightly does
not retry the seed.

If Helm reports `pending-*`, keep the schedule suspended. Check active
Jobs, `helm -n ubs-staging status ubs`, `helm -n ubs-staging history
ubs`, and migration and workload logs. When no Helm process is active,
have the release operator back up and recover the stale revision after
checking which migrations ran. Do not blindly delete Helm release
Secrets, uninstall, or roll back against an upgraded database. Fix the
cause and advance to a compatible release.

### Enable and verify MCP

Staging enables `https://api.ubs-stag.jcsmt.com/mcp` for read/write calls and
`https://api.ubs-stag.jcsmt.com/mcp/readonly` for read-only calls. The
shared resource audience is `https://api.ubs-stag.jcsmt.com/mcp`. Discovery
is at `/.well-known/oauth-protected-resource/mcp` on the same API hostname.
Use the `ubs-mcp-agent` client with issuer
`https://sso.ubs-stag.jcsmt.com/realms/ubs-staging`, Authorization Code with
PKCE S256, and callback `http://127.0.0.1:8765/callback`.

For an existing realm, drain deployment Jobs and suspend nightly as described
in [Coordinate deployments](#coordinate-deployments). Apply the updated
`deploy/staging/keycloak.yaml` and wait for the projected realm file to
update. Sign in to the Keycloak admin CLI from the Pod using the protected
configuration from [Manage Keycloak](#3-manage-keycloak). From a trusted
workstation with `kubectl` and `jq`, run:

```sh
bash deploy/staging/sync-mcp-clients.sh "$pod" "$pod_kcadm_config"
```

`pod` is the signed-in Keycloak Pod and `pod_kcadm_config` is the path to
`$work/kcadm.config` in that Pod. Exit the Pod shell to clear the admin
session. The sync migrates the known prior audience, removes the obsolete
read-only client and audience scope, and rejects unexpected drift. It does not
recreate the realm. Clients must sign in again for the new resource.

Before running the first release Job with migration `20270101041156`, stop
traffic to the old MCP routes and drain in-flight calls. The migration removes
temporary MCP state; an unfinished transfer must be restarted. Committed
sources and operation tokens are unaffected. Do not restore the previous MCP
binary against the migrated schema; disable MCP if the new deployment needs
to be withdrawn.

Apply both updated Job templates with nightly still suspended. After building
the selected revision's image set, run a non-destructive release Job. From a
workstation that can reach the API hostname, run
`bash deploy/staging/check-mcp.sh` to verify shared discovery and the anonymous
Bearer challenge on both endpoints. With a fresh MCP token, verify a read
tool call on `/mcp/readonly` and a write tool call on `/mcp` in a disposable
package. Write permissions are still enforced by the API. Verify that a
public API audience is rejected and that Web, API, CLI and seed builds still work.
To withdraw only the read/write endpoint, set `mcp.endpoints: readonly`.

The deployer creates the two internal workload TLS Secrets when needed.
Clean deploy and normal releases retain them. If preflight reports a missing
half of the pair or invalid credentials, pause deployments and restore both
`ubs-api-mcp-listener` and `ubs-mcp-api-client` from the same approved backup,
or coordinate replacement and restart both processes. Never copy Secret
contents to logs. Set `mcp.enabled: false` to withdraw all MCP routes and the
private listener without changing the credentials.

### Recover a stale deploy lock

An interrupted Job can leave `ubs-staging-deploy-lock` behind. Before
removing it, use [deployment coordination](#coordinate-deployments) to
hold nightly suspended, block manual Jobs and Helm work, and drain all
deployer Jobs and Pods. The ConfigMap's `.data.owner` is the owning Pod
UID and `.data.job` is the Job name:

```sh
kubectl -n ubs-staging get configmap ubs-staging-deploy-lock \
  -o jsonpath='{.data.owner}{"\t"}{.data.job}{"\n"}'
kubectl -n ubs-staging get pods \
  -o custom-columns='NAME:.metadata.name,UID:.metadata.uid,PHASE:.status.phase,DELETING:.metadata.deletionTimestamp'
kubectl -n ubs-staging get job JOB_NAME -o yaml
```

Look up the returned Job name and compare the exact Pod UID, not just a
Pod name. Only remove the lock if the owner Pod is absent or finished and
the Job is absent or terminal with no live Pods. A pending or terminating
Pod, an active Job or an API error is not evidence of a stale lock. If
confirmed, recheck the lock owner and have the authorized operator run
`kubectl -n ubs-staging delete configmap ubs-staging-deploy-lock`. Check
Helm and workload state before restoring the pre-maintenance nightly
suspension setting. If an interrupted clean Job left nightly suspended,
use the setting recorded before that Job, not the leftover suspension.
Never change the clean CronJob's suspension.

## Verify and maintain the Staging examples

On a fresh deployment, the seed creates five projects maintained by
`admin`, each with a `standard` repository for `x86_64`:

| Project | Repository path | Seed contents |
| --- | --- | --- |
| `SUSE:SLFO:1.2` | None | VM-free SLFO `_config` and pinned SLFO build-root RPMs, including the kernel and early-tool dependencies, but neither boot RPM (`kernel-obs-build` or `kernel-ubs`). Build and publish are disabled; no signing key is seeded. |
| `openSUSE:Backports:SLE-16.0` | `SUSE:SLFO:1.2/standard` | Upstream `_config` without boot RPM selections and the pinned Backports `hello` binary, an example alongside Leap's `hello` source build. Build and publish are disabled; no signing key is seeded. |
| `UBS:Bootstrap` | `SUSE:SLFO:1.2/standard` | Builds and publishes `kernel-ubs` from the local recipe in a container, without selecting a boot RPM or a VM in its own build root. |
| `openSUSE:Leap:16.0` | `UBS:Bootstrap/standard`, then `openSUSE:Backports:SLE-16.0/standard`, then `SUSE:SLFO:1.2/standard` | The adapted `_config` selects `kernel-ubs` from Bootstrap in `VMinstall`. The seed initializes a missing Leap signing key and submits five source packages for build and publication: `glibc`, `kernel` (`kernel-default`), `zlib`, `gawk`, and `hello`. |
| `home:admin` | `openSUSE:Leap:16.0/standard` | Its own signing key; empty for personal test packages. |

The seed only fills missing data. It preserves existing metadata, config
history (including a saved deletion), signing keys, same-name RPMs (even
at different versions), and packages with source history. On older
installations, a different repository path, an old `VMinstall` selection,
or a boot RPM in a base repository is a conflict, not permission to
overwrite metadata or delete artifacts. Stop, back up the affected data,
and arrange a separately authorized migration: review the saved
`_meta` and `_config`, correct the path, keep SLFO and Bootstrap VM-free,
select `kernel-ubs` for Leap, remove conflicting boot RPMs from the base
repositories, and verify the effective config before retrying.
The seed does not delete an old
synthetic `openSUSE:Leap:16.0:Base` project. Use an approved clean Job
only when a full wipe is intended, not to recover a seed timeout.
Nightly does not upgrade seeded RPMs.

### Prepare the Staging build pools

Have the platform owner approve an independent, certified RPM-capable
rootless Podman pool for `UBS:Bootstrap`, separate from the
native KVM pool `staging-kvm` used by Leap. Register the rootless Podman
workers in `staging-podman` and set `ubs-staging-site.bootstrap-worker-pool`
to the same name. A bootstrap worker must not require an existing boot
RPM to run its container builds.
Use the [Worker systemd guide](../worker/README.md) for runtime
certification, resource grants, and registration of both pools. The seed
and chart do not provision a new worker pool or credential for the
bootstrap project.

Use a Staging OIDC service-account client with the `ubs-dispatcher`
audience and `ubs-worker` role in `roles`. The existing
`ubs-worker-staging-primary` client can serve both pools if their operators
and hosts share a trust boundary; do not use the API or seed credential.
The client ID and `ubs-staging-worker-oidc` Secret do not change with
the worker pool name.
Configure each worker with its own stable ID, the approved pool name and
`x86_64` support. Do not reuse a worker ID bound to another subject.
Confirm a compatible CPU, memory and disk grant for the Podman worker.
After clean reinstalls the services, reconnect both pools and verify
that the dispatcher accepts the new registrations under their intended
names; the new database has no old registrations. A browser
administrator can check the available `worker_pools` with
`GET /ui-api/v1/resource-options`. The seed retries every five seconds
for up to 300 seconds per project if its pool has not registered yet.
Registration does not replace certification or confirm that a worker
can run the build.

### Verify the Staging build routing

The seed uses its admin OIDC Bearer credential to set both fields
through `GET` and conditional `PUT` on
`/ui-api/v1/projects/{project}/resource-policy`, preserving unrelated
policy fields. No browser edit is needed. The intended policies are:

| Project | `execution_provider` | `worker_pool` |
| --- | --- | --- |
| `UBS:Bootstrap` | `podman` | `staging-podman` via `UBS_SEED_BOOTSTRAP_POOL` (or another approved Podman pool) |
| `openSUSE:Leap:16.0` | `kvm` | `staging-kvm` |

The seed verifies both effective project values and reads back
`execution_provider` for each package via
`GET /ubs/v1/projects/{project}/packages/{package}/build-isolation`.
A stale `ETag`, mismatched readback or conflicting package override
stops the seed immediately; it retries only the
missing-pool response, using the original `ETag`. To verify routing
independently, a Staging browser administrator can read back both fields
in `effective` from the project endpoint and
`GET /ui-api/v1/projects/{project}/packages/{package}/resource-policy`
for `kernel-ubs` and each Leap package. These checks are read-only.
Do not relax Leap's `kvm` policy to fix scheduling.

After verifying routing, the seed uploads the three local recipe
sources, not a binary. It waits for a `succeeded` bootstrap build in a
`published` repository and exactly one nonempty source-built `kernel-ubs`
RPM for `x86_64`.
It then submits a nonpersistent `_buildinfo` solve for the Leap
repository and requires exactly one `kernel-ubs` VM-install
dependency from `UBS:Bootstrap/standard/x86_64` before uploading any
of the five Leap sources. The solve does not create a package or enqueue
a job. It checks selection, not the initrd contents or a VM boot.

### Resume a partial seed

The seed waits up to 900 seconds for bootstrap publication and the Leap
solve; set `UBS_SEED_PUBLISH_WAIT_SECONDS` (`0..900`) on a seed-only retry
to shorten that wait (`0` performs one check). The clean Job has a
separate 3600-second deadline for the entire operation, including Helm
and seeding. A queued or long-running build can outlast a seed invocation.

If a wait expires or a build fails, inspect the reported stage, worker
registration and grants, and bootstrap `_result` and `_log`. Review a
resource-policy conflict or concurrent update before retrying. Correct
the cause with separate authorization and let an already queued build
finish; do not wipe the database. Run a single seed-only retry from the
installed revision's checkout, not in parallel with a deployment.

Use an approved in-cluster runner with direct access to Staging UBS and
Keycloak, the protected seed credential mounted at
`/etc/ubs-seed-oidc/client-secret` (or set `UBS_SEED_SECRET_FILE` to its
protected file), and the Staging Kubernetes context with
[probe permissions](#staging-pesign). Set `UBS_SEED_BOOTSTRAP_POOL` to the
same approved pool name used by clean. The API endpoint and probe must
reach the same Staging installation. Run:

```sh
UBS_SEED_BOOTSTRAP_POOL="${UBS_SEED_BOOTSTRAP_POOL:?}" \
  bash deploy/staging/seed/seed.sh
```

The recipe default is `../../worker/kernel-ubs/rpm` relative to
`seed.sh`, independent of `UBS_SEED_DATA_DIR`. For a runner with a
different layout, set `UBS_SEED_RECIPE_DIR` to the directory holding the
same three source files from that revision. The retry fills in missing
data and preserves partial imports and existing signing keys. If Leap's
key already exists but lacks a certificate, the seed waits for the signer
to backfill it rather than rotating the key. A run with nothing left to
change reports `seed: no changes; all seed data already present`.

### Refresh the locks

To refresh the upstream project configs and both lock files together, run
`bash deploy/staging/seed/refresh-lock.sh` from the repository root with
`curl`, Perl and Docker (or set `CONTAINER_ENGINE=podman`). The engine must be
able to run the pinned Leap image for `linux/amd64`. The host needs access to
the public OBS API; the container also needs the openSUSE download CDN and
the checked-in OBS key files. The refresh derives `slfo.prjconf`
from the upstream [`SLFO _config`](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/_config)
without the VM-install and VM filesystem directives. It snapshots
[`Backports _config`](https://api.opensuse.org/public/source/openSUSE:Backports:SLE-16.0/_config)
as `backports.prjconf` and derives `prjconf` from the upstream
[`Leap _config`](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/_config)
and the local RPM consumer directives. It removes both boot RPM names
from upstream `VMinstall` directives in Leap and Backports, including
negated and duplicate entries, without changing the remaining VM inputs
or upstream export filters. It then adds one `VMinstall: kernel-ubs`
selection to Leap only.

The helper reads binary metadata from the two upstream OBS build
repositories and resolves the VM-free bootstrap recipe, the five Leap
recipes and the SLFO C++ toolchain in repository path order. The
generated bootstrap and Leap configs select installable providers for
the native RPM build root; OBS dependency ignores alone cannot satisfy
an RPM transaction. The helper verifies the selected RPM signatures,
rechecks each closure from the downloaded RPM headers, and runs a
dependency-checked `rpm --test` in an empty root with no scriptlets.
Only the not-yet-built boot RPM is omitted from the offline Leap solve.
`base.lock`
records each RPM's owning project, download path and SHA-256; it must
not contain `kernel-obs-build` or `kernel-ubs` from either upstream layer.
The source lock still uses signed Leap OSS metadata and RPMs. The
bootstrap source is local and is not an upstream source lock entry.
Review both lock diffs and configs before committing. A clean Job uses
the checked-in files and pinned checksums; it does not fetch new
configuration.

Downloads, extraction and uploads use the disk-backed `2Gi` `/work`
volume and stream data instead of buffering RPMs in memory. The Job keeps
its `100m` CPU and `512Mi` memory limits. Imports use the existing
`35Gi` source and `60Gi` repository PVCs.

### Verify the bootstrap RPM and all five KVM builds

1. Compare each base project's `/build/<project>/standard/x86_64/_repository`
   with its rows in `base.lock`, and all four configured projects'
   `/source/<project>/_config` responses with the checked-in configs.
   Confirm the bootstrap effective `_buildconfig` and `_buildinfo`
   don't select a boot RPM and that its build log and worker
   record show a container build in the approved pool. Verify the Leap
   path order and inherited Backports and SLFO layers. With `UBSC` and
   `OSCRC` set as in the [CLI sign-in procedure](#verify-cli-sign-in-after-a-clean-deployment),
   list the five Leap source packages and confirm the home project is empty:

   ```sh
   "$UBSC" --config "$OSCRC" ls openSUSE:Leap:16.0
   "$UBSC" --config "$OSCRC" ls home:admin
   ```

   Check `_pubkey` on `home:admin`. For Leap, use the
   [pesign read-only report](#staging-pesign); `_pubkey` alone cannot
   prove ownership or certificate readiness.
2. Download the published `kernel-ubs` RPM produced by
   `/build/UBS:Bootstrap/standard/x86_64/kernel-ubs`, not an RPM
   from an upstream base. With `rpm` set to its absolute path, inspect
   the archive in a disposable empty directory:

   ```bash
   set -o pipefail
   rpm -qp --qf '%{NAME} %{ARCH}\n' "$rpm"
   rpm2cpio "$rpm" | cpio -itv
   # Continue only if the listing has one regular, nonempty entry for
   # each root boot file and no other payload.
   rpm2cpio "$rpm" | cpio -id --no-absolute-filenames \
     './.build.kernel.kvm' './.build.initrd.kvm'
   lsinitrd .build.initrd.kvm
   sha256sum "$rpm" .build.kernel.kvm .build.initrd.kvm
   ```

   Require `kernel-ubs x86_64`, a matching kernel and initrd module
   tree, `virtio_pci`, `virtio_blk`, `vmw_vsock_virtio_transport` and
   `ext4` (built in or loadable), and `modprobe` and `mkfs.ext4` with
   their loader, libraries and configuration. Follow the
   [recipe inspection guide](../worker/kernel-ubs/README.md#native-build-and-inspection)
   for details. Record the RPM, kernel and raw initrd SHA-256 values.
3. Inspect `_buildinfo` for **each** Leap package:

   ```sh
   for package in glibc kernel zlib gawk hello; do
     osc -c "$OSCRC" api "/build/openSUSE:Leap:16.0/standard/x86_64/$package/_buildinfo"
   done
   "$UBSC" --config "$OSCRC" results openSUSE:Leap:16.0 -r standard -a x86_64
   ```

   Require one `kernel-ubs` entry with `vminstall="1"` and
   `project="UBS:Bootstrap"`, `repository="standard"` and `arch="x86_64"`
   in every solve. Require no `unresolvable` results and verify each
   package builds successfully on the native KVM pool. Correlate each
   package build log with the worker's `selected native KVM boot inputs`
   event for the same attempt. Its source repository must be the
   bootstrap repository; its `object`, `kernel` and `initrd` hashes
   must match the downloaded RPM, extracted kernel and raw initrd,
   respectively. The composed `final_initrd` is different from the raw
   initrd. Also require successful KVM launch and guest vsock handshake
   and confirm the running kernel release in guest boot/worker logs;
   selection alone is not proof of a boot. Verify downloadable artifacts.
   For `glibc`, confirm SLFO's `gcc-build` and `gcc-build-PIE` wrappers
   and GCC 13 in `_buildinfo`, GCC 13 in the build log, and successful
   compilation of `timezone/zic.c` without the GCC 15 attribute error.

## Bootstrap Staging with rootless Podman

This optional host-based route seeds an **existing** Staging installation.
It does not install the control plane or reset Staging. Follow
[Rootless Podman RPM worker](../worker/README.md#rootless-podman-rpm-worker)
to qualify and configure an independent physical-host pool for
`UBS:Bootstrap`. Follow [Prepare the Staging build pools](#prepare-the-staging-build-pools)
for the OIDC and grant checks. Use distinct worker IDs for the Podman
worker in `staging-podman` and the native KVM worker in `staging-kvm`.
Record the current routing, configs, and known-good boot inputs before
changing anything. If host or offer qualification fails, stop here.

For an existing Podman instance, follow the
[worker upgrade procedure](../worker/README.md#upgrade-an-existing-podman-worker):
drain and unregister the old instance before qualifying the replacement.
Confirm the slot's `Fixed` disk class matches
the certified budget divided by slots (rounded down), and record the
space and inode watermark results for the host filesystem. These
watermarks pause admission; they do not limit an individual build's writes.

Keep this bootstrap pool RPM-only unless each added format has separate
[package qualification evidence](../worker/README.md#qualify-additional-package-formats).
For four-format coverage, record the image and offer digests, offline
builds with frozen dependencies, downloadable outputs and successful
installs in disposable roots for RPM, Debian, Arch and Alpine. This is
separate from the real KVM kernel boot check below.

### Seed over HTTPS

Use the installed revision's checkout with Bearer
resource-policy support on an approved runner that can reach the public
Staging XML API, UI API, issuer and approved upstream endpoints. The
public hosts are split: `UBS_SEED_API` serves XML requests and
`UBS_SEED_UI_API` serves resource-policy requests. The latter defaults
to the same origin as `UBS_SEED_API` for in-cluster runs. The runner also
needs a namespace-scoped Staging kubeconfig with
[probe permissions](#staging-pesign) for the same installation. Set
`STAGING_KUBECONFIG` to that file and `UBS_SEED_BOOTSTRAP_POOL` to the
approved Podman pool name. Use the protected `ubs-staging-seed` client
credential file, not a worker credential. Keep TLS verification enabled
and shell tracing off:

```bash
set +x
KUBECONFIG="${STAGING_KUBECONFIG:?}" \
UBS_SEED_API=https://api.ubs-stag.jcsmt.com \
UBS_SEED_UI_API=https://ubs-stag.jcsmt.com \
UBS_SEED_ISSUER=https://sso.ubs-stag.jcsmt.com/realms/ubs-staging \
UBS_SEED_SECRET_FILE=/etc/ubs-seed-oidc/client-secret \
UBS_SEED_BOOTSTRAP_POOL="${UBS_SEED_BOOTSTRAP_POOL:?}" \
  bash deploy/staging/seed/seed.sh
```

Use the checked-in locks and recipe. See [Resume a partial seed](#resume-a-partial-seed)
for the recipe and data paths and the publication wait setting. A
timeout does not undo existing changes;
inspect the named stage, correct the cause, and rerun with the same
HTTPS settings rather than wiping data.

The seed sets and verifies the policies automatically. Independently
read back both values as described under
[Verify the Staging build routing](#verify-the-staging-build-routing).
The seed uploads only `kernel-ubs.spec`, `build-images.sh` and
`dracut.conf` as bootstrap sources, never a prebuilt boot RPM. Confirm
the pinned SLFO and Backports inputs match `base.lock`, the bootstrap
inherits the VM-free SLFO config, and its effective `_buildconfig` and
`_buildinfo` select the kernel and early tools without a boot RPM or a
VM dependency. The nonpersistent Leap solve must select exactly one
bootstrap `kernel-ubs` VM-install input.

### Verify publication, boot and pin changes

1. Use [Verify the bootstrap RPM and all five KVM builds](#verify-the-bootstrap-rpm-and-all-five-kvm-builds)
   to confirm publication from the approved Podman pool, inspect the exact
   two-file x86_64 boot payload, and record the RPM, kernel and raw initrd
   SHA-256 values. Keep that RPM and its source/config and dependency
   baseline as a known-good rollback point after it passes a real boot.
2. On the same qualified physical host, switch to the separate
   [native KVM instance](#connect-an-external-worker) after draining the
   Podman worker if reusing host resources. Use the KVM worker's distinct
   ID, configuration, state and cache, and its configured worker-role
   credential. Do not change the Leap policy or use a host kernel to bypass
   project boot.
   Verify an actual Leap `hello` build: match its frozen VM-install
   input and the worker's `selected native KVM boot inputs` event to the
   three recorded hashes, and require successful KVM launch, the guest
   vsock handshake, the expected running kernel release and downloadable
   published artifacts. A successful solve or selection log is not boot
   evidence. Use the linked verification section for the other four packages.
3. To exercise a changed upper-layer kernel, preserve the old boot RPM
   and a frozen assignment or isolated consumer pinned to its digest.
   Select the exact new `kernel-default` from a reviewed upper repository
   layer in the bootstrap build path. Verify it in bootstrap `_buildinfo`
   and leave the bootstrap dependencies VM-free. Rebuild and publish
   `kernel-ubs` with a distinct artifact version, repeating payload
   inspection and recording the new hashes and kernel release. Confirm a
   fresh Leap `hello` solve picks the new pin from `UBS:Bootstrap`, then
   verify a real KVM boot and build as above. Recheck a build still pinned
   to the old input and verify it selects and boots the old kernel; do not
   let a pin silently resolve to whichever RPM was published last.
4. If publication, selection or boot fails, stop new dispatch for the
   affected packages and drain or fence attempts before changing
   inputs. Restore the recorded known-good repository path, boot pin and
   policy; keep the candidate RPM out of the active path and preserve
   objects still needed by frozen assignments. Verify the exact old
   hashes and a successful KVM `hello` boot before resuming. If no
   certified configuration is available, leave jobs scheduled. Do not
   weaken isolation or reset Staging to recover.

## Connect an external Worker

Follow the [Worker systemd guide](../worker/README.md) to configure
`ubs-worker@staging` for `https://grpc.ubs-stag.jcsmt.com:443` and the
Staging issuer above. Install the `ubs-staging-worker-oidc` credential
as its protected secret file. For a native KVM worker, set `worker.pool`
to `staging-kvm` in the worker configuration. Additional pools can use
the same Staging worker client within the same trust boundary, but must
use distinct worker IDs. Do not share the client with production or the API.
Confirm that each instance drains independently
and that an RPM build publishes downloadable artifacts. Provide compatible
`kernel-ubs` and early boot tools through each build project's frozen
`VMinstall` inputs; the worker does not use boot files from the host.

For Debian, Arch, or Alpine coverage, configure a separate certified
[native Pod pool](../helm/ubs/docs/k3s-pod-worker.md), explicitly route the
test projects to it, and verify that each publishes downloadable artifacts.
Set `execution_provider` to `k8s-kata` for Kata or `k8s-userns` for user
namespaces. Keep projects that require native KVM on `kvm`.

### Upgrade the physical Staging workers

For upgrades within the same WorkerGateway revision, upgrade `ci-k3s-1` and
`ci-k3s-2` one at a time. For a revision change, drain and stop the worker
units on both hosts before upgrading the control plane; run the script
only once the new control plane is ready. Each host runs
`ubs-worker-kvm@staging-kvm.service` (pool `staging-kvm`, port `9464`)
and `ubs-worker-podman@staging-podman.service` (pool `staging-podman`,
port `9466`). The KVM unit is a site-local copy of `ubs-worker@.service`.
Both units read `/etc/ubs/worker-<instance>.yaml`.

On each Leap 16.0 host, run [upgrade-worker.sh](upgrade-worker.sh) from
the repository checkout. Record the previous verified binary and save
the Podman config for [rollback](../release/README.md#upgrade-or-roll-back).
Set `commit` to the target 40-character commit SHA or pass the verified
tagged image or digest directly (not `latest`).

```sh
deploy/staging/upgrade-worker.sh --dry-run "${commit:?set the release commit}"
sudo deploy/staging/upgrade-worker.sh "$commit"
```

Dry run prints the plan without pulling an image, reading host configs,
or changing the host. The upgrade retries the pull before taking either
unit offline. It then stops and drains both units, installs the new
binary with `install -m 0755`, and uses `restorecon` if available
(required on SELinux Enforcing hosts). Never `mv` the binary from `/tmp`
or `podman cp` it directly into `/usr/bin`: a leftover
`container_var_run_t` label can cause systemd `203/EXEC Permission denied`.

The script replaces `ghcr.io/kailiu42/ubs-worker:sha-…` image values under
the block-style `workloads.package.images` map in the Podman config.
If you use a different tag or registry, retain the saved config with
the standard image pins for a later upgrade to a different release. See
[Podman worker upgrades](../worker/README.md#upgrade-an-existing-podman-worker).
It validates the KVM config as root and the Podman config as
`staging-podman` before starting either service. Continue to the next
host only when both local `/readyz` endpoints return HTTP `200`.

If an upgrade fails after draining the units, do not continue to the
next host. For a same-revision rollback, stop and drain both units on the
affected host, restore the previous verified binary with `install` and `restorecon`,
restore the saved Podman config, and repeat config validation, startup,
and readiness checks.

Check script changes from the repository root:

```sh
bash -n deploy/staging/upgrade-worker.sh
shellcheck deploy/staging/upgrade-worker.sh
```
