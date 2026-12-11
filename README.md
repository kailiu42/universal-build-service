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

Unless explicitly stated otherwise, UBS source code is licensed under Apache-2.0 (see LICENSE and NOTICE). See [LICENSE](LICENSE).
Because the dependency graph includes Apache-2.0 components, distributed
binaries are provided under GPL-3.0-or-later.
