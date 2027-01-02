# UBS agent guide

Use this file to find the owning code, observe repository constraints, and
choose local checks. See [CONTRIBUTING.md](CONTRIBUTING.md) for PR and CI details.

## Workspace Map

The root [`Cargo.toml`](Cargo.toml) defines the Rust workspace. Domain names are
not always crate names. Use [`architecture.toml`](architecture.toml) for the
complete ownership and dependency rules; coordinate changes across domains.

| Domain or area | Location and responsibility |
| --- | --- |
| `ubs-data-db` | `crates/ubs-model` owns shared models; `crates/ubs-db` owns persistence and migrations. |
| `ubs-backend-core` | `crates/ubs-backend` is the API-facing facade; `crates/ubs-backend-server` hosts control-plane services. |
| Backend services | `crates/ubs-source` and `crates/ubs-repostore` manage source revisions and repository state; `crates/ubs-scheduler` and `crates/ubs-dispatcher` schedule and dispatch jobs. `crates/ubs-publisher` and `crates/ubs-signer` publish and sign artifacts. |
| `ubs-builder` | `crates/ubs-builder` owns native build execution and isolation. |
| `ubs-worker` | `crates/ubs-worker` is the worker daemon: it takes dispatched jobs and runs builds. |
| `ubs-api` | `crates/ubs-api` owns HTTP APIs, authentication, authorization, and request workflows. |
| `ubs-webui` | `webui/` contains the frontend; `crates/ubs-webui` serves it. |
| `ubs-cli` | `crates/ubs-cli` is the Rust CLI; `crates/ubs-cli-core` provides shared client logic. |
| `ubs-qa` | `crates/ubs-qa` holds black-box contract and regression tests through HTTP and CLI. |
| Tooling and operations | `xtask/` contains repo checks; `deploy/` contains deployment configuration and runbooks. |

## Hard Rules

- **Control-plane artifacts, deployment hosts, and PR CI: `x86_64` only**
  (Debian `amd64`). This applies to services such as `ubs-scheduler`,
  `ubs-srcserver`, `ubs-dispatcher`, `ubs-api`, and `ubs-webui`.
  Control-plane business data, dependency resolution, `repoarch` mappings
  (such as `aarch64` ↔ `arm64`), and worker routing must remain
  architecture-agnostic. Do not restrict them to `x86_64`.
- **Worker and builder: multiple build target architectures.** Design
  `ubs-worker` and `ubs-builder` for multiple targets. Implement and release
  non-`x86_64` executors as needed when corresponding hardware nodes are
  onboarded. Release `ubs-cli` for the platforms developers need.
- **Worker scope: no allowlist-based preflight rejections.** `ubs-worker`
  only fetches jobs, runs builds in isolation, and reports results. Do not
  reject upstream `prjconf` or `.spec` inputs (including `BuildFlags`,
  `Order`, and `Macros`) just because a directive is not recognized. Pass
  valid directives through unchanged to native build tools or defer to the
  component that owns the upstream semantics. Preserve three security
  boundaries: signing key isolation; no downgrade of build isolation or
  fallback to a different worker pool or architecture; and path traversal,
  symlink, authorization, and lease fencing protections.
- **Rust `osc` only.** Maintain `ubs-cli`; do not add online compatibility
  for upstream Python `osc` or write adapters for it.
- **Yocto follows native BitBake behavior.** Do not add UBS-specific
  behavior where BitBake already defines the result.
- **Native KVM uses the `kernel-ubs` contract (RFC-0010).** Build the
  boot package within the project using the distribution's native tooling.
  Do not implement an initramfs generator, kernel module dependency solver,
  or host-kernel fallback in the worker or builder.
- **Real-world corpus for external inputs.** Every change to an external
  input parser, validator, solver, builder, or publisher requires curated
  distribution boundary fixtures in path-filtered PR CI
  (`.github/actions/ci-changes`), not toy synthetic tests alone. This covers
  `prjconf`, `_meta`, `_multibuild`, `_link`, `_service`, `_constraints`,
  `_buildinfo`, `.spec`, `.changes`, `dsc`, `PKGBUILD`, `APKBUILD`, RPM/CPIO
  archives, repodata, and signing.
  Record provenance in `PROVENANCE.md`: RPM corpora must cover both openSUSE
  (Leap 16.0 / SLFO) and openEuler (24.03 LTS); Debian, Arch, Alpine, and
  Yocto must use their own upstream fixtures. Use at least 15 representative
  upstream samples per core parser (typically 15–30), with upstream golden
  or differential checks where available. Verify core E2E pipelines
  periodically on full distribution datasets. See
  [Real-world corpus and full-dataset E2E](CONTRIBUTING.md#real-world-corpus-and-full-dataset-e2e).
- **Audit all checks in the failing stage at once.** For runtime,
  container, KVM, or preflight failures, review every check in the same
  stage and function before filing a fix issue or writing a patch. Inspect
  the full `preflight()` function, `/proc/self/mountinfo`, or `native_inputs`
  validation as applicable. Fix related defects together and add regression
  tests rather than handling one failed check per patch.
- **Distro build-tool boundary.** When a command, tool, or script is
  missing from the buildroot, first determine whether it belongs to the
  external build engine (e.g. host-side `obs-build`'s `changelog2spec`)
  or comes from a standard distro buildroot package (e.g.
  `build-mkbaselibs`, `rpm-build`, or `post-build-checks`). For distro
  packages, fix `prjconf` (`Required:`, `Preinstall:`, or `Support:`) or
  the bootstrap seed. Follow the worker scope above: do not skip the
  step, add a fallback, or recreate the tool in `ubs-worker` or
  `ubs-builder`.
- **No dual runs against the old build engine.** Use real builds in the
  staging Verify project as the acceptance evidence for build behavior;
  see the [Staging runbook](deploy/staging/README.md).
- **Git and PRs.** Fetch `main` and start a clean topic branch from its latest
  commit. Sign off every commit with `git commit -s` (DCO). Never push
  directly to `main`. `open-build-service` and upstream `osc` are read-only
  reference repositories: do not submit commits or open PRs there.

## Targeted Checks

Run from the repository root using the pinned Rust toolchain. Choose the
affected crates and tests, including relevant callers, rather than repeatedly
running the full workspace suite. For example:

```sh
cargo fmt --all -- --check
cargo clippy --locked -p ubs-builder --all-targets -- -D warnings
cargo test --locked -p ubs-builder
```

Replace `ubs-builder` with the affected crate. For an integration test, add
`--test <target>`; use the same feature flags as CI for gated targets.
See [CI](.github/workflows/ci.yml) for feature flags and job selection.
Run `cargo xtask check-arch` for dependency boundary changes.

For frontend changes, run these from `webui/`; use the Node.js and pnpm
versions specified by the repo, and see `webui/package.json` for scripts:

```sh
pnpm install --frozen-lockfile
pnpm lint
pnpm typecheck
pnpm test
pnpm build
```

Use `pnpm test:e2e` for affected browser flows; see the CI Web UI job for
Playwright setup. Report what you ran in the PR; required CI still applies.

## Architecture SSOT

**RFC-0001 through RFC-0010 in Multica Workspace Docs are the living single
source of truth** for detailed architecture and interface contracts. Consult
the relevant RFC before changing a boundary or contract. This guide is only
an index; it does not duplicate RFC clauses, schemas, or project progress.
