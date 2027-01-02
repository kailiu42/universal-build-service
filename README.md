# UBS

UBS (Universal Build Service) is a Rust-based multi-format package and image
build service: the build backend and worker, web API and UI, and `ubsc` CLI.
PostgreSQL is the only supported database backend.

- `crates/`: shared models and persistence, backend, worker, API, CLI and
  compatibility test crates.
- `xtask/`: development tools, including the dependency boundary check.
- `webui/`: Web UI.
- [`deploy/helm/ubs/`](deploy/helm/ubs/): Helm chart.
- [`deploy/kind/`](deploy/kind/): local Kubernetes development environment.

## Linux releases

Official GitHub Releases (see the repository URL in [`Cargo.toml`](Cargo.toml)) publish
`ubs-worker` and `ubs-cli` archives for Linux `x86_64` and `aarch64`, with
one `SHA256SUMS` covering all four archives. Follow the
[release guide](deploy/release/README.md) to verify checksums and
provenance, check the host glibc floor, and install or roll back the
packages. Native KVM uses the project's verified guest boot inputs; it
does not need a separate runner archive or host-installed guest boot files.

Use the `ubsc` CLI release to connect to UBS.

## Quickstart

From the repository root, with the [quickstart prerequisites](docs/quickstart.md#prerequisites):

```sh
deploy/kind/ubs-kind.sh quickstart
```

Follow the [quickstart](docs/quickstart.md) to submit a package, inspect its
build, and install the signed RPM. The prototype is for a disposable local
kind cluster, not production. It builds spec-based RPMs on `x86_64` only.
The Web UI supports browsing and editing metadata and project configuration;
submit source files with `ubsc`.

For qualified Linux RPM targets, `ubsc build` uses the local native builder.
With effective `execution_provider: auto`, local native builds prefer
rootless Podman. An explicit `podman` or `kvm` policy selects that backend;
the Kubernetes providers are not available for local builds. Use
`--backend kvm` to request native KVM when the policy permits it. Native
execution requires replay evidence for the exact executable and backend
profile; without it, automatic selection stays on the legacy path and an
explicit `--backend` is rejected.

An online native build records verified inputs and the effective execution
provider policy for `ubsc build --offline`. Offline builds do not recheck
policy over the network; run online after policy or inputs change. `ubsc chroot`
reenters the last registered working root, or the one selected with `--root`,
without downloading inputs. Native Podman requires a preloaded digest-pinned
image, a verified `ubs-builder-runner`, and a dedicated size-capped filesystem
with reflinks.

### Local KVM builds

The project controls the entire KVM guest, including its kernel and early
userspace. Run KVM builds and reenter their roots only for projects you trust
to boot guest code. The kernel and initrd come from the verified project
`VMinstall` inputs (for example, `VMinstall: kernel-ubs`). A guest agent
declared by the project or inherited from its configuration takes precedence;
`ubsc` uses its embedded agent only if no agent is declared. A missing or
invalid required boot input fails the build; KVM failures do not fall back to
Podman.

The Linux host needs QEMU for the host architecture (`qemu-system-x86_64` or
`qemu-system-aarch64` under `/usr/bin`), access to `/dev/kvm` and
`/dev/vhost-vsock`, and reflink-capable storage for the build root. Local KVM
does not require UEFI, host-installed guest boot files, host obs-build, or
a separately installed runner archive.

When migrating from fixed guest boot files, unset these obsolete KVM overrides
before running `ubsc build` or `ubsc chroot` with KVM. Even an empty setting is
rejected. Podman is unaffected.

```sh
unset UBS_NATIVE_KVM_RUNNER UBS_NATIVE_KVM_FALLBACK_KERNEL \
      UBS_NATIVE_KVM_FALLBACK_INITRD UBS_NATIVE_KVM_BUNDLE \
      UBS_NATIVE_KVM_PUBLIC_KEY
```

To replace an older KVM root or offline snapshot, run
`ubsc build --backend kvm --clean REPO ARCH` online from the same package
checkout for the same target. `ubsc chroot` reenters a compatible registered
root using that root's own frozen boot inputs, not the current online cache.

Offline KVM replay requires a verified snapshot from an online build with the
target architecture and the exact frozen `kernel-ubs` package. Both the worker
and local build append their own embedded guest agent. Offline replay never
downloads missing inputs, uses host boot files, or updates the snapshot. If
the inputs cannot be verified, repeat the online clean build for that target.
`--clean` does not bypass offline verification or remove other profiles'
roots. To reclaim that space, remove an unused dedicated root directory when
no operation is using it, or use a new `--root` to keep builds separate.

## Development

With [rustup](https://rustup.rs/), run `cargo build --workspace --locked` and
`cargo test --workspace --locked`. See [CONTRIBUTING.md](CONTRIBUTING.md) for
the other checks and contribution guidelines.

## License

Unless explicitly stated otherwise, UBS source code is licensed under the
Apache License, Version 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Exceptions:
- [`crates/ubs-solv`](crates/ubs-solv) and
  [`crates/ubs-solv-sys`](crates/ubs-solv-sys) remain under
  GPL-2.0-or-later (see each crate's `LICENSE`).
- [`crates/ubs-buildrecipe`](crates/ubs-buildrecipe) remains under
  GPL-2.0-only OR GPL-3.0-only (see its `LICENSE`).
- [`tools/solver-oracle`](tools/solver-oracle) is GPL-2.0-or-later and used
  only as a black box in tests; no crate or production binary includes it.
- [`images/yocto-executor`](images/yocto-executor) remains under
  GPL-2.0-only (standalone BitBake subprocess runner).
- [`deploy/worker/kernel-ubs`](deploy/worker/kernel-ubs) packaging
  recipe scripts are Apache-2.0, while their binary package metadata retains
  `GPL-2.0-or-later` / `GPL-2+` for the packaged Linux kernel and initramfs
  payloads.
- Vendored third-party source keeps its own license, including libsolv in
  [`third_party/libsolv/libsolv`](third_party/libsolv/libsolv)
  (BSD-3-Clause).

Distributed binaries that link the GPL-licensed crates (`ubs-backend`,
`ubs-api`, and `ubs-worker`) and their OCI images (`ubs-backend`,
`ubs-publisher`, `ubs-api`, `ubs-worker`, and `ubs-pod-worker`) are provided
under `GPL-3.0-only`. The `ubs-source-services` OCI image bundles Apache-2.0
UBS launchers with upstream GPL-2.0 and MIT source service packages and is
provided under `Apache-2.0 AND GPL-2.0-only AND MIT`. All other workspace
binaries and runtime OCI images built from `deploy/container/Containerfile`
(`ubsc`, `ubs-webui`, `ubs-mcp`, `ubs-builder-runner`, `ubs-guest-agent`,
`ubs-admin`, `ubs-service-runner`, etc.) are provided under
`Apache-2.0`. The standalone `ubs-yocto-executor` image built from
`images/yocto-executor` remains under `GPL-2.0-only`.
