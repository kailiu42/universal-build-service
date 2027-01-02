# UBS contract tests

`ubs-qa` checks UBS over HTTP against fixed expectations. It checks status,
selected XML fields and schemas, and response bodies without consulting a
second instance. Run commands from the repository root. For schema assertions,
install `xmllint` (`libxml2-utils` on Ubuntu) and load the pinned schemas from
a local `open-build-service` Git checkout:

```sh
bash crates/ubs-qa/scripts/sync-upstream-api.sh /path/to/open-build-service
```

## Run against a disposable UBS instance

Set `UBS_COMPAT_UBS_URL` to the API base URL. The smoke suite reads `/about`
anonymously. The authenticated suites use the following tokens from the
process environment:

| Identity | Environment variable |
| --- | --- |
| `admin` | `UBS_COMPAT_UBS_TOKEN` |
| `alice` | `UBS_COMPAT_UBS_ALICE_TOKEN` |
| `bob` | `UBS_COMPAT_UBS_BOB_TOKEN` |

```sh
cargo run --locked -p ubs-qa -- check-contracts
cargo run --locked -p ubs-qa -- contract --suite smoke --suite p1 --suite p2
```

`check-contracts` checks scenario, fixture and schema references locally
without sending requests. `contract` uses `targets/ubs-kind.toml` by default;
pass `--target` to select a different target. Reports are written to
`target/compat/report/report.json` and `report.md`; use `--report-dir` to
keep runs separate. Exit code `1` indicates a failed expectation and `2`
indicates a configuration, transport or cleanup error.

The suites create and delete test projects and packages. P2 also changes the
instance-wide `enforce_project_keys` setting and restores it during teardown.
Do not run against production, reuse real credentials or share the target with
other writers. Do not run two suites concurrently against the same instance.
Check reports before sharing them and discard the instance if cleanup is
interrupted.

## Write contract scenarios

Start with [the smoke scenario](scenarios/smoke/about.toml). Put scenarios in
`scenarios/<suite>/`, give steps unique names and declare expected status and
response details in the scenario. Derive expectations from the public
contract or fixed test inputs, not from a response observed during the run.
Captures can carry server-generated values into later requests; they do not
replace assertions about behavior. Put project removal in teardown and
remove the same project in setup to make a subsequent run repeatable.

The Compatibility workflow runs these suites against the disposable UBS API
configured by the repository. To reproduce locally, use
`scripts/kind-contract.sh` in this crate. It refuses to reuse an existing
`ubs-dev` cluster. Build the `admin`, `backend`, `api`, `publisher` and
`worker` [images](../../deploy/container/README.md) first:

```sh
(
  set -e
  script=crates/ubs-qa/scripts/kind-contract.sh
  "$script" up
  trap '"$script" down' EXIT
  "$script" deploy smoke
  "$script" contract
)
```

For native RPM/DEB installation, repository metadata, signature and
publishing checks, use the [kind end-to-end runbook](e2e/README.md).

For offline package diagnostics, reproducibility evidence and observed
downstream rebuild counts, use the [`denoise` runbook](e2e/denoise/README.md).

## MCP operation inventory

```sh
cargo run --locked -p ubs-qa -- mcp inventory
```

The command reconciles the published API, Web and osc inventory with the QA
requirements and writes `target/compat/report/inventory-diff.json`. A clean
inventory does not imply runtime coverage. Use the
[MCP Kind run](e2e/README.md#mcp-acceptance) for live evidence.

## Leap kernel and EFI signing

On a disposable x86-64 Linux build host with KVM, run the upstream baseline
from the repository root. The output directory must not already exist.
The baseline does not require a running UBS instance or staging credentials.
It uses Podman, QEMU, dracut, `mke2fs`, an installed host kernel with matching
modules, and the offline verifier tools listed below. Building the pinned
`obs-sign` needs Git, make, a C compiler, Perl and GnuPG. `UBS_PESIGN_CACHE`
selects the cache for downloaded Leap RPMs.

```sh
bash crates/ubs-qa/scripts/pesign.sh baseline target/pesign-report
bash crates/ubs-qa/scripts/pesign.sh verify target/pesign-report
```

The baseline builds the tiny fixture using Leap 16.0 `brp-99-pesign`
(`pesign-obs-integration-10.2+git20250219.c99462c-160000.3.1.x86_64`).
The real upstream `obs-sign` bulk CPIO signatures are compared with the
same key's per-file signatures and checked with `openssl dgst`. The generated
`pesign-repackage.spec` runs once in a KVM guest. Only the certificate and
signed inputs enter the guest, never the temporary private key. The harness
checks that the source and exempt RPMs are byte-for-byte unchanged before
signing the final RPM headers. The report includes the toolchain versions,
certificate fingerprint, ordered archive member paths, types, sizes and
SHA-256 hashes, and verification results.

For offline UBS acceptance, prepare an evidence directory from a trusted
first-round manifest and the final downloads:

- `_projectcert.crt`: trusted project X.509 certificate in PEM format.
- `project.asc`: trusted project OpenPGP public key. The verifier uses a fresh
  RPM database containing only this key and requires a valid RSA header signature.
- `rpms/`: the complete expected set of signed final RPMs.
- `expected.tsv`: one headerless row per first-round RPM:
  `repacked|source|exempt<TAB>NEVRA<TAB>payload-SHA256`. Use `-` for repacked
  RPMs. Use `NAME-EPOCH:VERSION-RELEASE.ARCH` with explicit epoch `0` when
  absent and `.src` for source RPMs. For source and exempt RPMs, hash the
  **uncompressed cpio stream** from `rpm2cpio` before repackaging.
- `targets.tsv`: one headerless `module|pe<TAB>RPM-basename<TAB>/payload/path`
  row per module or image to verify. For example:
  `module<TAB>example-1-1.x86_64.rpm<TAB>/usr/lib/modules/example.ko.zst`.
  Include both target types; supported module suffixes include `.ko`,
  `.ko.xz`, `.ko.gz` and `.ko.zst`.

Run `pesign.sh verify EVIDENCE` with Cargo, RPM tools, OpenSSL,
the module decompressors and `sbverify` (`sbsigntools`; override the executable
with `UBS_PESIGN_SBVERIFY`). This checks the exact RPM set, passthrough
payloads, detached Linux module PKCS#7 signatures, and embedded PE signatures
and image integrity. The verifier streams each repacked RPM named in the
target list once, checks every target, and fails on missing or duplicate
targets or any verification error. It does not restore archive paths.
No signing credentials are required. The upstream baseline also needs GNU cpio.

For controlled runs with the same test key, use
`pesign.sh archive CERT REQUEST SIGNATURE [REFERENCE]` to independently verify
the bulk signature archive and optionally compare it to a second archive.
Both signature archives must use the request basename plus `.sig`; keep them
in separate directories. Do not compare raw signatures across different keys
or publish staging intermediate archives.
