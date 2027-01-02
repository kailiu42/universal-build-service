# Debian trixie .dsc fixtures

These are paired Debian 13 (trixie) `main` source packages. The Debian
archive [Sources.xz](https://deb.debian.org/debian/dists/trixie/main/source/Sources.xz) index
used for selection had SHA-256 `b449439c113900c8607c1005f7a1ec0704d0f3b7376ba312b2150c79e4e4e06c`. Each pool download
was checked against its `Checksums-Sha256` row; control archives were
also checked against the associated `.dsc`. No packaging scripts ran.

Every `.dsc` is the complete, unmodified pool file, including its
OpenPGP envelope. The archive checksums are provenance; the fixture
does not validate signatures. `Binary`, `Package-List`, and checksum
fields are retained even though the recipe parser does not use them.

Case manifests select OBS architectures. Where present `target.conf`
is test configuration, not a distribution input. Canonical results
come from the isolated obs-build Perl oracle, pinned to `20261204`
(`a1d70618b41ab5bc2f31985ae20d9af106060745`). From the workspace root:

```sh
tools/recipe-parity/oracle/regen-golden.sh --curated debian-dsc
```

## apt `3.0.4`

- Published descriptor: [apt_3.0.4.dsc](https://deb.debian.org/debian/pool/main/a/apt/apt_3.0.4.dsc).
- SHA-256: `efc029dbfb0e264dfb38a8bf34398a8d3709cd35a463c270153b59e2e4ffb404`. Crop: none (complete file).
- Coverage: Architecture-selected SQV/Rust dependencies, doc profiles and `Build-Depends-Indep`.

## binutils `2.44-3`

- Published descriptor: [binutils_2.44-3.dsc](https://deb.debian.org/debian/pool/main/b/binutils/binutils_2.44-3.dsc).
- SHA-256: `5abd1ae1adb61fd8ecbadfdc16668738668e81c745884aefa0ce97791b2a74b8`. Crop: none (complete file).
- Coverage: Multilib architecture lists, architecture-qualified conflicts, `:any` and many cross-target binaries.

## cmake `3.31.6-2`

- Published descriptor: [cmake_3.31.6-2.dsc](https://deb.debian.org/debian/pool/main/c/cmake/cmake_3.31.6-2.dsc).
- SHA-256: `70a8dfd49b8bb8735f617986330f23af8deae876c6c30c036e6694edfe2c5b54`. Crop: none (complete file).
- Coverage: Positive bootstrap and cross profiles, `:native`, conjunctive restrictions and Hurd exclusion.

## debhelper `13.24.2`

- Published descriptor: [debhelper_13.24.2.dsc](https://deb.debian.org/debian/pool/main/d/debhelper/debhelper_13.24.2.dsc).
- SHA-256: `1a1b02c71676ac47ef134d98f837d1766e5aebd0b280295a590937951b811d76`. Crop: none (complete file).
- Coverage: Native source, an `all`-only architecture, positive maintainer CI profiles and an independent binary stanza.

## dpkg `1.22.22`

- Published descriptor: [dpkg_1.22.22.dsc](https://deb.debian.org/debian/pool/main/d/dpkg/dpkg_1.22.22.dsc).
- SHA-256: `fc481d9b87cd4416cd55673cc1fa716b57480a6b23253ac0d87c1abbfad4c964`. Crop: none (complete file).
- Coverage: Native version with no Debian revision, positive author profiles and commented continuations.

## ffmpeg `7:7.1.5-0+deb13u1`

- Published descriptor: [ffmpeg_7.1.5-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/f/ffmpeg/ffmpeg_7.1.5-0+deb13u1.dsc).
- SHA-256: `9ed2ed34cbe7f056eeebbe9045c5e2d15e41b5b053fe7c8ba6979a0b6fb081ce`. Crop: none (complete file).
- Coverage: Epoch 7, nested packaging profiles, positive and negated architecture lists, many libraries.

## gcc-14 `14.2.0-19`

- Published descriptor: [gcc-14_14.2.0-19.dsc](https://deb.debian.org/debian/pool/main/g/gcc-14/gcc-14_14.2.0-19.dsc).
- SHA-256: `7db1e202cce66617e9134a662c877a3a773de5b612fd52179815877e0ecfb847`. Crop: none (complete file).
- Coverage: Architecture-restricted cross-compiler and multilib chains, `:native` and hundreds of binary declarations.

## glibc `2.41-12+deb13u5`

- Published descriptor: [glibc_2.41-12+deb13u5.dsc](https://deb.debian.org/debian/pool/main/g/glibc/glibc_2.41-12+deb13u5.dsc).
- SHA-256: `eba607a62d96947f8b7dbef8606d2e0c87f115393105bcf0f5bc1cee882a1e63`. Crop: none (complete file).
- Coverage: Architecture-specific system headers and tooling, `:native` and arch/indep field separation.

## gnumach `2:1.8+git20250702-1`

- Published descriptor: [gnumach_1.8+git20250702-1.dsc](https://deb.debian.org/debian/pool/main/g/gnumach/gnumach_1.8+git20250702-1.dsc).
- SHA-256: `997263baba511d35631f5094cc9e7b8bb7861527d19952fa24fc26f1e220f9a0`. Crop: none (complete file).
- Coverage: Epoch 2 and `any-CPU` source architecture normalization with an explicit Hurd target.

## llvm-toolchain-19 `1:19.1.7-3`

- Published descriptor: [llvm-toolchain-19_19.1.7-3.dsc](https://deb.debian.org/debian/pool/main/l/llvm-toolchain-19/llvm-toolchain-19_19.1.7-3.dsc).
- SHA-256: `1559a483908ca0c8d4124448a551da5f87ab644771352a5335b1b01d07fe732f`. Crop: none (complete file).
- Coverage: Epoch 1, architecture-qualified alternatives, stage1 filtering, conflicts and interleaved comments.

## mesa `25.0.7-2+deb13u1`

- Published descriptor: [mesa_25.0.7-2+deb13u1.dsc](https://deb.debian.org/debian/pool/main/m/mesa/mesa_25.0.7-2+deb13u1.dsc).
- SHA-256: `c3605bc68cd140db19523c1b80ecd4aa1d77d5b528f15902995ef9ddbbc8f07e`. Crop: none (complete file).
- Coverage: Linux-qualified architectures, driver dependencies and an `any`-only source architecture.

## musl `1.2.5-3.1~deb13u1`

- Published descriptor: [musl_1.2.5-3.1~deb13u1.dsc](https://deb.debian.org/debian/pool/main/m/musl/musl_1.2.5-3.1~deb13u1.dsc).
- SHA-256: `972970614ed9159b04343b7f85bdf16f565b4a903f05d97e57dc730c7b0b8066`. Crop: none (complete file).
- Coverage: Explicit architecture list mixing plain and `musl-linux-CPU` names; release revision with tilde.

## openssh `1:10.0p1-7+deb13u4`

- Published descriptor: [openssh_10.0p1-7+deb13u4.dsc](https://deb.debian.org/debian/pool/main/o/openssh/openssh_10.0p1-7+deb13u4.dsc).
- SHA-256: `73fed3fd77d60925ed342bcb0afd3c037e4ea0d39333107bf617aa90f859910f`. Crop: none (complete file).
- Coverage: Epoch 1, PAM/SELinux architecture restrictions and versioned alternatives.

## perl `5.40.1-6+deb13u1`

- Published descriptor: [perl_5.40.1-6+deb13u1.dsc](https://deb.debian.org/debian/pool/main/p/perl/perl_5.40.1-6+deb13u1.dsc).
- SHA-256: `92d1cfb32167d77fada7284f1c291de72f93eb896f5cfd58247d020182b403a8`. Crop: none (complete file).
- Coverage: Architecture-conditioned dependencies and `nocheck` filters; binary package version substitutions.

## postgresql-17 `17.12-0+deb13u1`

- Published descriptor: [postgresql-17_17.12-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/p/postgresql-17/postgresql-17_17.12-0+deb13u1.dsc).
- SHA-256: `e406fdcde8e58a616e65b84237ca1f1d92605ad4c3fc5a5264815439b8fc1611`. Crop: none (complete file).
- Coverage: Long negated architecture lists, LLVM and zstd profiles and native database test dependencies.

## python3.13 `3.13.5-2+deb13u5`

- Published descriptor: [python3.13_3.13.5-2+deb13u5.dsc](https://deb.debian.org/debian/pool/main/p/python3.13/python3.13_3.13.5-2+deb13u5.dsc).
- SHA-256: `4be84e20fb902354fa86955e2fbea6e8bdbd158f54833423488308a9b3532662`. Crop: none (complete file).
- Coverage: Cross/test profiles, `:any`, e.g. `!or1k` and Linux-specific dependencies.

## qemu `1:10.0.13+ds-0+deb13u1`

- Published descriptor: [qemu_10.0.13+ds-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/q/qemu/qemu_10.0.13+ds-0+deb13u1.dsc).
- SHA-256: `a426c892e5369058c3423816c8625bc8010bb5a58ece57261f62b64ee4d765ad`. Crop: none (complete file).
- Coverage: Epoch 1, all three build-dependency classes, conflicts, `:any`/`:native` and dense inline comments.

## rustc `1.85.1+dfsg1-1+deb13u1`

- Published descriptor: [rustc_1.85.1+dfsg1-1+deb13u1.dsc](https://deb.debian.org/debian/pool/main/r/rustc/rustc_1.85.1+dfsg1-1+deb13u1.dsc).
- SHA-256: `b1ad5619fd417f5a6f2ea9b80f911733bb8872e52e3b2f045fd0529417f45be2`. Crop: none (complete file).
- Coverage: Packaging bootstrap selection with both profile polarities, architecture filters and many `:native` dependencies.

## systemd `257.13-1~deb13u1`

- Published descriptor: [systemd_257.13-1~deb13u1.dsc](https://deb.debian.org/debian/pool/main/s/systemd/systemd_257.13-1~deb13u1.dsc).
- SHA-256: `1b3405d671a82d1e20c9d99f52d4336aafe8543b28d04e91b7f1f586d3a667c7`. Crop: none (complete file).
- Coverage: Disjunctive and conjunctive profile groups, architecture-qualified dependencies and `:native`.

## util-linux `2.41.5-0+deb13u1`

- Published descriptor: [util-linux_2.41.5-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/u/util-linux/util-linux_2.41.5-0+deb13u1.dsc).
- SHA-256: `43e9b2cbebd10fdc598c4ad10217c8202c28de53af6eafc892c8e9b5cbf3a3a5`. Crop: none (complete file).
- Coverage: Compound profiles and OS wildcards, conflict and version constraints, libraries and command packages.

## wine `10.0~repack-6`

- Published descriptor: [wine_10.0~repack-6.dsc](https://deb.debian.org/debian/pool/main/w/wine/wine_10.0~repack-6.dsc).
- SHA-256: `473ba1ffd6f51ed3025d1d041edc94296e7bfbc6a82baafd660c841fbd7a5453`. Crop: none (complete file).
- Coverage: Repacked upstream version with tilde, explicitly listed binary architectures and split Wine binaries.
