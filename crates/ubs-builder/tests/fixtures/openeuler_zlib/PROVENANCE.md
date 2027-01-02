# openEuler 24.03 LTS SP5 zlib fixture

[`rpms.lock`](rpms.lock) preserves every x86_64 and noarch binary pin from
the openEuler [`base.lock`][base] in [PR #94][pr], plus the exact original
`zlib-1.2.13-7.oe2403sp5.src.rpm` pin from that revision's
[`corpus.toml`][corpus]. Binary paths are prefixed with `everything/x86_64/`
and the source path with `source/`, both relative to the official
[SP5 repository root][repo]. The binary list is the full pinned corpus
closure, not a new dependency resolution or a hand-pruned zlib subset.

[`RPM-GPG-KEY-openEuler.asc`](RPM-GPG-KEY-openEuler.asc) is the unchanged
[SP5 release key][key] from the same revision, fingerprint
`8AA16BF9F2CA5244010DCA963B477C60B675600B`. Run
`bash prepare.sh /path/to/fixture-cache` to prepare the flat cache and
print its `UBS_OPENEULER_ZLIB_FIXTURE` setting. The script checks each
locked SHA-256, including for cached files, and verifies the RPM signatures
in the pinned openEuler amd64 [container][images] using an empty RPM
database with only this key imported. Downloads try the [official
European mirror][eu], the [official repository][repo], [Huawei
Cloud][huawei], and [Tencent Cloud][tencent] in that order. Every mirror
uses the same locked paths, SHA-256 hashes, and signature checks.

UBS-853 uses these inputs to rebuild the unmodified SRPM through the
production Podman executor. Its bootstrap list includes the locked
`tpm2-tss` (a dependency of `ima-evm-utils-libs`) and `gmp` (a dependency
of `coreutils`) to complete the runtime libraries of UBS-834's SP5
`Preinstall` payloads.
Downstream UBS-834 can reuse the same lock, verified cache, and upstream
SRPM without resolving a second package set. This fixture does not depend
on the QA harness at runtime.

[pr]: https://github.com/kailiu42/universal-build-service/pull/94
[base]: https://github.com/kailiu42/universal-build-service/blob/edc15575891b5ae2cf9df8f1d8e99e30abf111ad/crates/ubs-qa/e2e/corpus/openeuler/base.lock
[corpus]: https://github.com/kailiu42/universal-build-service/blob/edc15575891b5ae2cf9df8f1d8e99e30abf111ad/crates/ubs-qa/e2e/corpus/openeuler/corpus.toml
[key]: https://github.com/kailiu42/universal-build-service/blob/edc15575891b5ae2cf9df8f1d8e99e30abf111ad/crates/ubs-qa/e2e/corpus/openeuler/keys/RPM-GPG-KEY-openEuler.asc
[images]: https://github.com/kailiu42/universal-build-service/blob/edc15575891b5ae2cf9df8f1d8e99e30abf111ad/crates/ubs-qa/e2e/images.toml
[repo]: https://repo.openeuler.org/openEuler-24.03-LTS-SP5/
[eu]: https://de-repo.openeuler.org/openEuler-24.03-LTS-SP5/
[huawei]: https://mirrors.huaweicloud.com/openeuler/openEuler-24.03-LTS-SP5/
[tencent]: https://mirrors.tencent.com/openeuler/openEuler-24.03-LTS-SP5/
