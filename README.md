# UBS

UBS (Universal Build Service) is a Rust-based multi-format package and image
build service: the build backend and worker, web API and UI, and `ubsc` CLI.
PostgreSQL is the only supported database backend.

The repository contains the initial workspace and CI. The build service is
not available to deploy yet.

- `crates/`: shared models and persistence, backend, worker, API, CLI and
  compatibility test crates.
- `xtask/`: development tools, including the dependency boundary check.
- `webui/`: Web UI.
- [`deploy/helm/ubs/`](deploy/helm/ubs/): Helm chart.
- [`deploy/kind/`](deploy/kind/): local Kubernetes development environment.

With [rustup](https://rustup.rs/), run `cargo build --workspace --locked` and
`cargo test --workspace --locked`. See [CONTRIBUTING.md](CONTRIBUTING.md) for
the other checks and contribution guidelines.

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
