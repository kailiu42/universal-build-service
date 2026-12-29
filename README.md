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
`ubs-worker`, `ubsc`, and the native KVM runner for Linux `x86_64`.
Follow the [release guide](deploy/release/README.md) to verify the
checksums and provenance, check the host glibc floor, and install or roll
back the packages. The native KVM runner does not include a kernel or initrd.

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
It defaults to rootless Podman only when the source package's effective
isolation policy permits it. Use `--backend kvm` to require a VM. Native
execution requires replay evidence for the exact executable and backend
profile; without it, automatic selection stays on the legacy path and an
explicit `--backend` is rejected.

An online native build records verified inputs and the effective isolation
policy for `ubsc build --offline`. The offline build does not recheck policy
over the network; run online after policy or inputs change. `ubsc chroot`
reenters the last registered working root, or the one selected with `--root`,
without downloading inputs. Native Podman requires a preloaded digest-pinned
image, a verified `ubs-builder-runner`, and a dedicated size-capped filesystem
with reflinks. KVM requires reflink-capable storage. Install the runner archive
for the host architecture at `/usr/lib/ubs/native-runner.cpio` and the
dedicated kernel and initrd from `kernel-obs-build` at `/boot/kernel.obs.guest`
and `/boot/initrd.obs.guest`. Local KVM always boots a fixed pair; it never uses
a project's `VMinstall: kernel-obs-build` as boot input or requires UEFI.

Use `UBS_NATIVE_KVM_RUNNER` to specify a different runner and set
`UBS_NATIVE_KVM_FALLBACK_KERNEL` and `UBS_NATIVE_KVM_FALLBACK_INITRD` together
to specify a different pair. Use absolute paths. Invalid explicit paths do not
fall back to the defaults. Use only a dedicated guest kernel and its matching
guest-safe initrd, never the running host's kernel and initrd.
Files must be readable and host-managed: use root-owned, non-symlink paths
without group or other write access. The same checks apply when running `ubsc`
as a non-root user. Unset the obsolete `UBS_NATIVE_KVM_BUNDLE` and
`UBS_NATIVE_KVM_PUBLIC_KEY`; setting either returns a migration error.

A different boot profile cannot reuse the old build root or offline snapshot.
After changing boot components, update the replay evidence for the executable
and new profile, then run `ubsc build --backend kvm --clean REPO ARCH` online for
the same target before using `ubsc chroot` or `ubsc build --offline`. `--clean`
does not bypass boot preflight or remove other profiles' roots. To reclaim that
space, remove an unused dedicated root directory when no operation is using it,
or use a new `--root` to keep builds separate.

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
- [`images/yocto-executor`](images/yocto-executor) remains under
  GPL-2.0-only (standalone BitBake subprocess runner).
- Vendored third-party source keeps its own license, including libsolv in
  [`crates/ubs-solv-sys/vendor/libsolv`](crates/ubs-solv-sys/vendor/libsolv)
  (BSD-3-Clause).

Distributed binaries that link the GPL-licensed crates (`ubs-backend`,
`ubs-api`, and `ubs-worker`) are provided under GPL-3.0-only. All other
workspace binaries (`ubsc`, `ubs-webui`, `ubs-mcp`, `ubs-builder-runner`,
`ubs-guest-agent`, `ubs-admin`, `ubs-planner`, `ubs-service-runner`, etc.)
are provided under Apache-2.0.
