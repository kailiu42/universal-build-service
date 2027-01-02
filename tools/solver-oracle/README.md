<!-- SPDX-License-Identifier: GPL-2.0-or-later -->

# Solver oracle

This GPL-2.0-or-later tool is a test-only black box. The container pins
perl-BSSolv, obs-build, and libsolv and runs offline on supplied fixtures. No
Rust crate or shipped binary links to or bundles this tool.

See [the solver case protocol](../../testdata/solver/README.md) for how to
regenerate and compare fixtures. Clean-room implementers may execute the
oracle but must not read its Perl source.
