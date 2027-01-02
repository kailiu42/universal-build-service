# Debian trixie debian/control fixtures

These are paired Debian 13 (trixie) `main` source packages. The Debian
archive [Sources.xz](https://deb.debian.org/debian/dists/trixie/main/source/Sources.xz) index
used for selection had SHA-256 `b449439c113900c8607c1005f7a1ec0704d0f3b7376ba312b2150c79e4e4e06c`. Each pool download
was checked against its `Checksums-Sha256` row; control archives were
also checked against the associated `.dsc`. No packaging scripts ran.

Each input is the exact regular `debian/control` member from the stated
source archive, either complete or cropped to a contiguous prefix
ending after the second complete binary stanza. No text within that
prefix is changed, so comments, folding and substvars remain intact.
The binary stanzas check that the parser stops at the end of source
metadata rather than treating binary dependencies as build inputs.
The archive contains the package copyright and licensing notices in
`debian/copyright`. The member hash is for the uncropped control file.

Case manifests select OBS architectures. Where present `target.conf`
is test configuration, not a distribution input. Canonical results
come from the isolated obs-build Perl oracle, pinned to `20261204`
(`a1d70618b41ab5bc2f31985ae20d9af106060745`). From the workspace root:

```sh
tools/recipe-parity/oracle/regen-golden.sh --curated debian-control
```

## apt `3.0.4`

- Published descriptor: [apt_3.0.4.dsc](https://deb.debian.org/debian/pool/main/a/apt/apt_3.0.4.dsc).
- Archive: [apt_3.0.4.tar.xz](https://deb.debian.org/debian/pool/main/a/apt/apt_3.0.4.tar.xz); SHA-256 `e853aec49afbe520ebcd4dbcbc98e1c55262c6bf1c119cf43e6aec69752443c6`.
- Member: `apt-3.0.4/debian/control`; SHA-256 `2301cec70b95f601952fddb7a3dc6a954f87902e1a5d521c47889a2eec688650`.
- Crop: none (complete member); fixture SHA-256 `2301cec70b95f601952fddb7a3dc6a954f87902e1a5d521c47889a2eec688650`.
- Coverage: Architecture-selected SQV/Rust dependencies, doc profiles and `Build-Depends-Indep`.

## binutils `2.44-3`

- Published descriptor: [binutils_2.44-3.dsc](https://deb.debian.org/debian/pool/main/b/binutils/binutils_2.44-3.dsc).
- Archive: [binutils_2.44-3.debian.tar.xz](https://deb.debian.org/debian/pool/main/b/binutils/binutils_2.44-3.debian.tar.xz); SHA-256 `555c856d6fb5a797c2692c24c3083e7b1a76811a470eaab01d90c969c2f92784`.
- Member: `debian/control`; SHA-256 `a9edda2d66f250929e2ec2fe13e95c1240aaa1dbb222bbc9f57605f63efc23ba`.
- Crop: lines 1–58 (first 2981 bytes); fixture SHA-256 `7b14219c7e3f37d9aa732275cce696ddc7be3f41495e56559cf43b25f20cd949`.
- Coverage: Multilib architecture lists, architecture-qualified conflicts, `:any` and many cross-target binaries.

## cmake `3.31.6-2`

- Published descriptor: [cmake_3.31.6-2.dsc](https://deb.debian.org/debian/pool/main/c/cmake/cmake_3.31.6-2.dsc).
- Archive: [cmake_3.31.6-2.debian.tar.xz](https://deb.debian.org/debian/pool/main/c/cmake/cmake_3.31.6-2.debian.tar.xz); SHA-256 `ec672b42c986ca2190453fd78dd0a2adf3004d15f8a2b7eb0124345b178963d1`.
- Member: `debian/control`; SHA-256 `90d312f34fb7436f028a176ff01fd17ecd535db76d3e235db7c328edb16a05f0`.
- Crop: none (complete member); fixture SHA-256 `90d312f34fb7436f028a176ff01fd17ecd535db76d3e235db7c328edb16a05f0`.
- Coverage: Positive bootstrap and cross profiles, `:native`, conjunctive restrictions and Hurd exclusion.

## debhelper `13.24.2`

- Published descriptor: [debhelper_13.24.2.dsc](https://deb.debian.org/debian/pool/main/d/debhelper/debhelper_13.24.2.dsc).
- Archive: [debhelper_13.24.2.tar.xz](https://deb.debian.org/debian/pool/main/d/debhelper/debhelper_13.24.2.tar.xz); SHA-256 `ac986bd9b4eb356e0f77aaee8e0e9f992377fb7932c7d8e2fce312572b4cec03`.
- Member: `work/debian/control`; SHA-256 `166aef2c0d1a18df65d13f9704e7966087bbd17b084ae25d281a579ec41c79e9`.
- Crop: none (complete member); fixture SHA-256 `166aef2c0d1a18df65d13f9704e7966087bbd17b084ae25d281a579ec41c79e9`.
- Coverage: Native source, an `all`-only architecture, positive maintainer CI profiles and an independent binary stanza.

## dpkg `1.22.22`

- Published descriptor: [dpkg_1.22.22.dsc](https://deb.debian.org/debian/pool/main/d/dpkg/dpkg_1.22.22.dsc).
- Archive: [dpkg_1.22.22.tar.xz](https://deb.debian.org/debian/pool/main/d/dpkg/dpkg_1.22.22.tar.xz); SHA-256 `d5ea9f132deec8030b50ab2a02ade2b49f0c7a195805a302c8301156fe833a57`.
- Member: `dpkg-1.22.22/debian/control`; SHA-256 `b3d634f933ec01838c9e75fa053bb199a4ed333f20fb9ab2b7c4ea54676527b5`.
- Crop: lines 1–110 (first 3559 bytes); fixture SHA-256 `cc4eccfe4342ff8447310df908940af57cb942d7863d7990639eea0be2af883c`.
- Coverage: Native version with no Debian revision, positive author profiles and commented continuations.

## ffmpeg `7:7.1.5-0+deb13u1`

- Published descriptor: [ffmpeg_7.1.5-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/f/ffmpeg/ffmpeg_7.1.5-0+deb13u1.dsc).
- Archive: [ffmpeg_7.1.5-0+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/f/ffmpeg/ffmpeg_7.1.5-0+deb13u1.debian.tar.xz); SHA-256 `a1be51d8a10744952fe94fa318bf71bbc8074bed0951382c079ab7ef227f74ef`.
- Member: `debian/control`; SHA-256 `358f85cde1e5885318d32ca698cb4e4b1b82c744371fdc50f05ec718769ece57`.
- Crop: lines 1–244 (first 7033 bytes); fixture SHA-256 `8da0c56de8abe5b6012aa2d901a8b3d319d0c569adeaf7da4ee312aee0027b10`.
- Coverage: Epoch 7, nested packaging profiles, positive and negated architecture lists, many libraries.

## gcc-14 `14.2.0-19`

- Published descriptor: [gcc-14_14.2.0-19.dsc](https://deb.debian.org/debian/pool/main/g/gcc-14/gcc-14_14.2.0-19.dsc).
- Archive: [gcc-14_14.2.0-19.debian.tar.xz](https://deb.debian.org/debian/pool/main/g/gcc-14/gcc-14_14.2.0-19.debian.tar.xz); SHA-256 `31cbab4bafa48aa1c540497bd8098cbcf98e673778f927651ed944709f687781`.
- Member: `debian/control`; SHA-256 `fae5239d8f2f0c0c6cfd8083a0e6d1814add5187868ab94b73d5ded92646b9ed`.
- Crop: lines 1–56 (first 4076 bytes); fixture SHA-256 `fb214b09f37c29bbaa8ada3d4d0aa0ff32e3513fe614232c7042aeb1d935500f`.
- Coverage: Architecture-restricted cross-compiler and multilib chains, `:native` and hundreds of binary declarations.

## glibc `2.41-12+deb13u5`

- Published descriptor: [glibc_2.41-12+deb13u5.dsc](https://deb.debian.org/debian/pool/main/g/glibc/glibc_2.41-12+deb13u5.dsc).
- Archive: [glibc_2.41-12+deb13u5.debian.tar.xz](https://deb.debian.org/debian/pool/main/g/glibc/glibc_2.41-12+deb13u5.debian.tar.xz); SHA-256 `9f2cc9eaafec40954c7120e593376d6c964f531d596005529409dbaffdba16a6`.
- Member: `debian/control`; SHA-256 `87504ca22eb7ab786ece65b69f4e9b2b70dd74563013ca397f0ecc6711e7e0fc`.
- Crop: lines 1–59 (first 2454 bytes); fixture SHA-256 `b222ad505aceab21214e7470589c0ffb55cf0002cdb4789ff3f6c0741cdb7322`.
- Coverage: Architecture-specific system headers and tooling, `:native` and arch/indep field separation.

## gnumach `2:1.8+git20250702-1`

- Published descriptor: [gnumach_1.8+git20250702-1.dsc](https://deb.debian.org/debian/pool/main/g/gnumach/gnumach_1.8+git20250702-1.dsc).
- Archive: [gnumach_1.8+git20250702-1.debian.tar.xz](https://deb.debian.org/debian/pool/main/g/gnumach/gnumach_1.8+git20250702-1.debian.tar.xz); SHA-256 `8d68776085d5989fd82ceee8e9a4013c84078f6e061c47e3374544c5fe84d613`.
- Member: `debian/control`; SHA-256 `0f2137a2382a308fc76d139cf4a69f1cce2bfebaa96d277691296a1628835d6c`.
- Crop: lines 1–34 (first 1468 bytes); fixture SHA-256 `85cd3a363283f47925e5a30c019c2b5a5410801395623b6b994e0f991d1a9ed7`.
- Coverage: Epoch 2 and `any-CPU` source architecture normalization with an explicit Hurd target.

## llvm-toolchain-19 `1:19.1.7-3`

- Published descriptor: [llvm-toolchain-19_19.1.7-3.dsc](https://deb.debian.org/debian/pool/main/l/llvm-toolchain-19/llvm-toolchain-19_19.1.7-3.dsc).
- Archive: [llvm-toolchain-19_19.1.7-3.debian.tar.xz](https://deb.debian.org/debian/pool/main/l/llvm-toolchain-19/llvm-toolchain-19_19.1.7-3.debian.tar.xz); SHA-256 `bcbccbc6ae715ac84bd21bb7e1175fba483abc0993a6066aa49236c473bce7df`.
- Member: `debian/control`; SHA-256 `182139accfb19e98ec5a86077e240e68fe5c43421ed470ad83e1b22f48ac0da5`.
- Crop: lines 1–78 (first 4000 bytes); fixture SHA-256 `b68e5cdb05a2018c0a4b53c5e87962e5e6be33ef8fe18b302a53c07da2d6acb2`.
- Coverage: Epoch 1, architecture-qualified alternatives, stage1 filtering, conflicts and interleaved comments.

## mesa `25.0.7-2+deb13u1`

- Published descriptor: [mesa_25.0.7-2+deb13u1.dsc](https://deb.debian.org/debian/pool/main/m/mesa/mesa_25.0.7-2+deb13u1.dsc).
- Archive: [mesa_25.0.7-2+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/m/mesa/mesa_25.0.7-2+deb13u1.debian.tar.xz); SHA-256 `7ea51db6f4c6a39d28269975b7f652e37333a283819557c5901cbd3eccee446a`.
- Member: `debian/control`; SHA-256 `d62664e7606056ef5bb0095561f44514b74423ba050da1cf166fd0aa3fc5fe6e`.
- Crop: lines 1–102 (first 4248 bytes); fixture SHA-256 `acdde0edd9fda8f18fd97b7a190f44a93c75f546ae6f5d7885056096428f9bd6`.
- Coverage: Linux-qualified architectures, driver dependencies and an `any`-only source architecture.

## musl `1.2.5-3.1~deb13u1`

- Published descriptor: [musl_1.2.5-3.1~deb13u1.dsc](https://deb.debian.org/debian/pool/main/m/musl/musl_1.2.5-3.1~deb13u1.dsc).
- Archive: [musl_1.2.5-3.1~deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/m/musl/musl_1.2.5-3.1~deb13u1.debian.tar.xz); SHA-256 `46fdfb271edc2f035d8d4063ff2e299734409693e781e69e4b77e0a9a495072e`.
- Member: `debian/control`; SHA-256 `5a660768868aa8a2e65d1495667f3d780d01c68a68e24f11bd0a374ef787aa1e`.
- Crop: none (complete member); fixture SHA-256 `5a660768868aa8a2e65d1495667f3d780d01c68a68e24f11bd0a374ef787aa1e`.
- Coverage: Explicit architecture list mixing plain and `musl-linux-CPU` names; release revision with tilde.

## openssh `1:10.0p1-7+deb13u4`

- Published descriptor: [openssh_10.0p1-7+deb13u4.dsc](https://deb.debian.org/debian/pool/main/o/openssh/openssh_10.0p1-7+deb13u4.dsc).
- Archive: [openssh_10.0p1-7+deb13u4.debian.tar.xz](https://deb.debian.org/debian/pool/main/o/openssh/openssh_10.0p1-7+deb13u4.debian.tar.xz); SHA-256 `102e1065030c6002acabd7f896eeba1462bf54b4d7393bac34b0308312868ec6`.
- Member: `debian/control`; SHA-256 `49b8d0ef4b110d33a7720fc379cd5a6be6246ae8342671c79c4fba182165b038`.
- Crop: lines 1–107 (first 3323 bytes); fixture SHA-256 `29b37df8a530273de2816ed8f1bfa1d350113176b0a066a0725d0553c0c1d909`.
- Coverage: Epoch 1, PAM/SELinux architecture restrictions and versioned alternatives.

## perl `5.40.1-6+deb13u1`

- Published descriptor: [perl_5.40.1-6+deb13u1.dsc](https://deb.debian.org/debian/pool/main/p/perl/perl_5.40.1-6+deb13u1.dsc).
- Archive: [perl_5.40.1-6+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/p/perl/perl_5.40.1-6+deb13u1.debian.tar.xz); SHA-256 `5ee76db601d6f4638433ab9b0f5bd5cfb15b102a79d902ff282e762becb7e724`.
- Member: `debian/control`; SHA-256 `2187fe0c6dde30d193c5ccd276dcd195ffc42b2af306d2f02cacdce5b5f7283c`.
- Crop: lines 1–103 (first 3132 bytes); fixture SHA-256 `22144c0f71aaa062e8094e7d7bbdd8f83feaebc7244e1932ca3bcaf7c256d4b5`.
- Coverage: Architecture-conditioned dependencies and `nocheck` filters; binary package version substitutions.

## postgresql-17 `17.12-0+deb13u1`

- Published descriptor: [postgresql-17_17.12-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/p/postgresql-17/postgresql-17_17.12-0+deb13u1.dsc).
- Archive: [postgresql-17_17.12-0+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/p/postgresql-17/postgresql-17_17.12-0+deb13u1.debian.tar.xz); SHA-256 `2e02b8b27ec24abf8ee8ed3395703b02708bdf35284b65b254e84bc27351b5b6`.
- Member: `debian/control`; SHA-256 `8cc7c3600c97351bdc089db01b60a2ed133d993cc48a7fe5b2dd2e54ef639708`.
- Crop: lines 1–98 (first 2866 bytes); fixture SHA-256 `37fd7431823d6937c690766af43c9bafc0ab31cad262d0c891613ab57ad81b7a`.
- Coverage: Long negated architecture lists, LLVM and zstd profiles and native database test dependencies.

## python3.13 `3.13.5-2+deb13u5`

- Published descriptor: [python3.13_3.13.5-2+deb13u5.dsc](https://deb.debian.org/debian/pool/main/p/python3.13/python3.13_3.13.5-2+deb13u5.dsc).
- Archive: [python3.13_3.13.5-2+deb13u5.debian.tar.xz](https://deb.debian.org/debian/pool/main/p/python3.13/python3.13_3.13.5-2+deb13u5.debian.tar.xz); SHA-256 `a51f456e654ce2c9b40cc1db8005e5041cdb0b2c3aa96ab0871c49fe95280366`.
- Member: `debian/control`; SHA-256 `112208cb72bd8d71ea4faaec9033a8044123ea455ef9265ea60cb4c23098179e`.
- Crop: lines 1–69 (first 2552 bytes); fixture SHA-256 `8d13606d98efc099d55ffd5970fd515333da03c45ea1157fcd1d6840dd81539e`.
- Coverage: Cross/test profiles, `:any`, e.g. `!or1k` and Linux-specific dependencies.

## qemu `1:10.0.13+ds-0+deb13u1`

- Published descriptor: [qemu_10.0.13+ds-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/q/qemu/qemu_10.0.13+ds-0+deb13u1.dsc).
- Archive: [qemu_10.0.13+ds-0+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/q/qemu/qemu_10.0.13+ds-0+deb13u1.debian.tar.xz); SHA-256 `da73c092f5684c551b0334d675eb16a3dec91e1edea94759cfb1102fa4a0364e`.
- Member: `debian/control`; SHA-256 `fe6b43a846bf6d5259cc95e1098c6cd78570a4747639279433c9d60f52f097c5`.
- Crop: lines 1–241 (first 16626 bytes); fixture SHA-256 `d9fae809db1d3fd36dd25f11196d7da56498dc353ad0a26ebfc6e3f0b82b0ad0`.
- Coverage: Epoch 1, all three build-dependency classes, conflicts, `:any`/`:native` and dense inline comments.

## rustc `1.85.1+dfsg1-1+deb13u1`

- Published descriptor: [rustc_1.85.1+dfsg1-1+deb13u1.dsc](https://deb.debian.org/debian/pool/main/r/rustc/rustc_1.85.1+dfsg1-1+deb13u1.dsc).
- Archive: [rustc_1.85.1+dfsg1-1+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/r/rustc/rustc_1.85.1+dfsg1-1+deb13u1.debian.tar.xz); SHA-256 `5cd897ba67287ea3d58c2c8f5be6c90c0a3ad7cd890f55e16c595a92a4db352f`.
- Member: `debian/control`; SHA-256 `f7c2f7e5ed707bdb5cf894e2b5c490070797b208bffdffa4cfe7abb90df58187`.
- Crop: lines 1–114 (first 4127 bytes); fixture SHA-256 `18eff12569b6448ed018b8ab45655d2eb22d49a7217cea76513b04ee00dca1ad`.
- Coverage: Packaging bootstrap selection with both profile polarities, architecture filters and many `:native` dependencies.

## systemd `257.13-1~deb13u1`

- Published descriptor: [systemd_257.13-1~deb13u1.dsc](https://deb.debian.org/debian/pool/main/s/systemd/systemd_257.13-1~deb13u1.dsc).
- Archive: [systemd_257.13-1~deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/s/systemd/systemd_257.13-1~deb13u1.debian.tar.xz); SHA-256 `9c6e435d613b996efcdb3b7dd9a4cebaa745333a3f64dc722f3fad646f1fdc1a`.
- Member: `debian/control`; SHA-256 `c0eb8bf3846e989a19ef7166d5b7c15056745a524b0b754626189ca8a1dcb383`.
- Crop: lines 1–158 (first 6345 bytes); fixture SHA-256 `a959fa08cb5aaaea08c45a494c3fa48542b3d72759da589f1929a5f31cedf9ad`.
- Coverage: Disjunctive and conjunctive profile groups, architecture-qualified dependencies and `:native`.

## util-linux `2.41.5-0+deb13u1`

- Published descriptor: [util-linux_2.41.5-0+deb13u1.dsc](https://deb.debian.org/debian/pool/main/u/util-linux/util-linux_2.41.5-0+deb13u1.dsc).
- Archive: [util-linux_2.41.5-0+deb13u1.debian.tar.xz](https://deb.debian.org/debian/pool/main/u/util-linux/util-linux_2.41.5-0+deb13u1.debian.tar.xz); SHA-256 `5b327ccd22f0f4ed28a389870aa51d04ecedb8693e52a1d122850f2b3188cbf6`.
- Member: `debian/control`; SHA-256 `3f9ff1015a263906b45094949abb28bd8e8c0b5c2fd1176762de1553696fb305`.
- Crop: lines 1–128 (first 3430 bytes); fixture SHA-256 `9b52eb0d1a9a0efecf1911d4c65c150d7d7b86194df60bf32007b5d3c75dbfac`.
- Coverage: Compound profiles and OS wildcards, conflict and version constraints, libraries and command packages.

## wine `10.0~repack-6`

- Published descriptor: [wine_10.0~repack-6.dsc](https://deb.debian.org/debian/pool/main/w/wine/wine_10.0~repack-6.dsc).
- Archive: [wine_10.0~repack-6.debian.tar.xz](https://deb.debian.org/debian/pool/main/w/wine/wine_10.0~repack-6.debian.tar.xz); SHA-256 `2a8343e7da627528a348e591fcf4531a9935512d771f896226b5f375d4898679`.
- Member: `debian/control`; SHA-256 `b39fe82e849c2f8afcce7ea299a152a8182d9441a0f30c8ad41d7b6b58600b43`.
- Crop: none (complete member); fixture SHA-256 `b39fe82e849c2f8afcce7ea299a152a8182d9441a0f30c8ad41d7b6b58600b43`.
- Coverage: Repacked upstream version with tilde, explicitly listed binary architectures and split Wine binaries.
