# openSUSE source corpus provenance

Recorded from `https://api.opensuse.org/public/source/` on 2027-01-02. The project
component identifies the distribution snapshot (Factory/Tumbleweed, Leap
16.0/15.1, openSUSE 11.4 Update, or SUSE SLFO Main) or the named OBS devel
project. `OBS revision N` in the version field means the package has no
usable version in its raw revision history.

- **B**: complete unexpanded source directory under `files/`. The package spec
  and available upstream license notices were reviewed; originals and license
  notices inside the upstream archives remain unmodified.
- **M**: only upstream directory XML and selected OBS metadata. M samples do
  not redistribute source archives, specs, patches, or changelogs. A declared
  M license describes the package where known, not a decision to redistribute
  it. `metadata/expanded/` is explicitly from the generated snapshot.

Each `upstream.xml` and `expanded.xml` is the original API response, not a
reconstructed file list. Link target pins come from `_link` `baserev` or the
explicit `link_rev` in the index. Server-service expansions are pinned by the
recorded service digest in `expanded_rev`. OBS may still report later service-run
status in raw directory XML at the same source revision; comparing its SHA-256
makes that drift visible. The source-tree inventory covers 38
cassettes; retained artifacts total 3,110,912 bytes and the largest B file
is 776,716 bytes.

## Boundaries and exclusions

The release-manifest group covers six SLFO Main trees. Multibuild includes the
old `<package>` spelling, but this collection does not claim a genuine
`buildemptyflavor` sample. The three `obscpio` cassettes contain actual
obs_scm source archives and companion `.obsinfo`; the smaller SCMSync
`build.specials.obscpio` archives are tagged separately. All apply/topadd/delete
XML records are real; apply/delete share one complete permitted source link,
while topadd is metadata-only. The two Latin-1 cassettes are distinct actual
revisions of the same package, both in `.spec`, not `.changes`. Candidates
for Latin-1 `.changes` in older `less`/`patchutils` had GPL licenses;
`pure-ftpd` bundled licenses outside the allowlist (including a NetBSD
advertising-clause BSD license and GPL source), and `xaw3d` included X11
terms distinct from SPDX MIT. `pixman` and legacy `deltarpm` archives bundle
GPL-licensed material and are not redistributed. This is a curated sample,
not a complete survey for non-UTF-8 file names.

## Artifact inventory

The exact download URL and SHA-256 of every retained artifact are listed below.
`index.json` records the same SHA-256 for offline validation. The commit
expectation is derived locally, not downloaded.

### `slfo-kernel-source`

OBS source revision **27**, package version **6.12.0**; form **M**, license: `GPL-2.0-only`.

Large source inventory and legacy `<package>` multibuild syntax. Source payload omitted (GPL and archives larger than 1 MiB).

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_multibuild` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/kernel-source/_multibuild?rev=27> | `ba6247eec36f49240e7bc35e9047fa5443591c779f6baab1eaef45b3f1c70773` |
| `metadata/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/kernel-source/_scmsync.obsinfo?rev=27> | `a8f4e3100b85de0ac9fcd78d48574f23ccadeb8c0a4e8e144be4a5431d168297` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/kernel-source?rev=27> | `ae4790ea098f850ee80f86442f6dc8af2a69c4e8091714bfde2186a1d21128d9` |

### `slfo-gcc13`

OBS source revision **3**, package version **13.5.0+git10516**; form **M**, license: `GPL-3.0-or-later AND GPL-3.0-or-later WITH GCC-exception-3.1`.

Cross-toolchain flavors and SCMSync metadata. Source payload omitted (GPL with GCC exceptions and large archives).

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_multibuild` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/gcc13/_multibuild?rev=3> | `9d2cc5694288a87bde69bfb19b039e91de4b2871a477c02d991a3ffd07b246e0` |
| `metadata/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/gcc13/_scmsync.obsinfo?rev=3> | `afe10cb4f940990941bd400d17bce259065e1ebb60531593239bb30a467861a8` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/gcc13?rev=3> | `a50aa07a5cfbd1fab9ac0b4ad3db8a53bca8e2e29b7909f9737a9a4922753e7f` |

### `slfo-bash`

OBS source revision **1**, package version **5.2.MACRO**; form **M**, license: `GPL-3.0-or-later`.

Manifest only: GPL package. The OBS history version contains `MACRO` literally.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/bash?rev=1> | `2046c099f84025357459db2ede4c4b283269d20f601cac42e44b4082adbf66f7` |

### `slfo-binutils`

OBS source revision **5**, package version **2.47**; form **M**, license: `GFDL-1.3-only AND GPL-3.0-or-later`.

Manifest only: GPL/GFDL package.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/binutils?rev=5> | `9d8060264684ef08ca0c7299327cebcfc4a10229e76cbca1bbaf310ade9f5794` |

### `slfo-glibc`

OBS source revision **15**, package version **2.40**; form **M**, license: `GPL-2.0-or-later AND LGPL-2.1-or-later AND LGPL-2.1-or-later WITH GCC-exception-2.0`.

Manifest only: mixed GNU licenses. The license shown is the main spec declaration.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/glibc?rev=15> | `cf80ed9a02e517a8bdc9cb137db798271e5455d28c6658d46397d4e58127705c` |

### `slfo-systemd`

OBS source revision **11**, package version **257.13**; form **M**, license: `LGPL-2.1-or-later AND GPL-2.0-only`.

Manifest only: LGPL/GPL subpackages and large archives.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/systemd?rev=11> | `863f1861171bfe73949d365963d6b03bc6a57b332201897b736b5b80697c7b0e` |

### `slfo-libyaml`

OBS source revision **1**, package version **0.2.5**; form **M**, license: `MIT`.

Manifest only despite the main MIT declaration: the distributed archive bundles GPL-licensed generated documentation scripts and Autotools helper files.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/libyaml/_scmsync.obsinfo?rev=1> | `7be2038f8372f9842b8c69c5e288e5b637fe93881a88f627fbed42a8d65328fc` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/libyaml?rev=1> | `cd77a24985a1e43a128a7d678e3e8b1dfcecbbc86183d3a5c665eba3473709bb` |

### `slfo-utf8proc`

OBS source revision **1**, package version **2.10.0**; form **B**, license: `MIT`.

The independently fetched `history.xml` is the evidence for `expect.json`,
which extracts only the package version and OBS vrev. Replaying a single
commit with the same raw tree using the repository's pinned OBS Perl
`oracle/commitinfo.pl` also returned version `2.10.0` and vrev `1`.
The SCMSync cpio contains packaging special files, not the upstream archive.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expect.json` | Derived from `history.xml`, cross-checked using the pinned OBS oracle | `92e07443451dfc097532061f8c7164ee80a7aa91aa6676e130e6690f2fde49f7` |
| `files/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/_scmsync.obsinfo?rev=1> | `2f1649076120da4ebbfdbc9e17f2be207649025e903d849090b600586c758f49` |
| `files/build.specials.obscpio` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/build.specials.obscpio?rev=1> | `3689babfe48af853b73651146babe83072ffeda8ccc729e10be824de4020d8d1` |
| `files/utf8proc-2.10.0.tar.gz` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/utf8proc-2.10.0.tar.gz?rev=1> | `6f4f1b639daa6dca9f80bc5db1233e9cbaa31a67790887106160b33ef743f136` |
| `files/utf8proc.changes` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/utf8proc.changes?rev=1> | `12fb343a9d660c0da2ae5c4fcd25e57ba84aaaf9b14b9e616306acb99312c415` |
| `files/utf8proc.spec` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/utf8proc.spec?rev=1> | `ef42b98c0c732be553dddf2cd8359bb76ca0e01de64f3126e91126ffd0b94c92` |
| `history.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc/_history?rev=1> | `568028c9ce01652b7872b66c25d0fb389e07f8c5fc7a8affd3589088c016fe94` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/utf8proc?rev=1> | `cd76e9b48ec7bac360135beec7ac08239b5e4c1cf077cf2cc84398a39bcb212e` |

### `slfo-bzip2`

OBS source revision **2**, package version **1.0.8**; form **M**, license: `BSD-3-Clause`.

Manifest only: did not establish allowlisted licensing across all bundled packaging helpers.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/bzip2/_scmsync.obsinfo?rev=2> | `27332cce6c4c74268b06b61851de36d86ba55e63dc041ca9d97b8bd3a30d0ee8` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/bzip2?rev=2> | `10aed5ea9c2082fecc146825091822787a7e48f39b9b285eff9632aa9d6a8df8` |

### `slfo-lua54`

OBS source revision **1**, package version **5.4.7**; form **B**, license: `MIT`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_multibuild` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/_multibuild?rev=1> | `2a7539533b426c4edeace3a2ee073fdd5476069b7351a1c210163afde73846ab` |
| `files/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/_scmsync.obsinfo?rev=1> | `aecec862b72b3320de6a0a1b9a6e521b737d21ac97ad546a88b7ef161a6bed24` |
| `files/attrib_test.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/attrib_test.patch?rev=1> | `ccc61556c6ca4b4f467354fc799e99b61f8de677c3d9560e94a19ca743253dbe` |
| `files/baselibs.conf` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/baselibs.conf?rev=1> | `d0c0ef4cd2e521f93f5d652868f4f04e156046f2eb5d9e05ac0638d26d54737b` |
| `files/build.specials.obscpio` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/build.specials.obscpio?rev=1> | `d0f4f4f1bd9287c8f7460185e826ed1c6a49b4d5b0f7b7214c6aa8080cc802b9` |
| `files/execresult.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/execresult.patch?rev=1> | `1fea552c22aaceb11ead20d5f04ce4fb3aed75bfd09d4924bb5c52599303c5b2` |
| `files/files_test.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/files_test.patch?rev=1> | `a2955325c772c162ae4c953b6408b77c14ccaf50d32963412a2fb6ce7de8a081` |
| `files/lua-5.4.7-tests.tar.gz` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/lua-5.4.7-tests.tar.gz?rev=1> | `8a4898ffe4c7613c8009327a0722db7a41ef861d526c77c5b46114e59ebf811e` |
| `files/lua-5.4.7.tar.gz` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/lua-5.4.7.tar.gz?rev=1> | `9fbf5e28ef86c69858f6d3d34eccc32e911c1a28b4120ff3e84aaa70cfbf1e30` |
| `files/lua-build-system.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/lua-build-system.patch?rev=1> | `043057a56fc6f5dccefd8dbbb3a24e3d302b5808675dd4e7abde8d74a2804d4f` |
| `files/lua54.changes` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/lua54.changes?rev=1> | `c17610be661631b322ccfde356599014441bec91413620546ae8e9067ca85605` |
| `files/lua54.spec` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/lua54.spec?rev=1> | `b099a4690c68e491463733b538553a28351d3aac5214086fa1be0a6af1986b17` |
| `files/main_test.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/main_test.patch?rev=1> | `4424cef238a398337011a4de6a83e805286c6c1a9b4ced6e113057f70d3801bf` |
| `files/shared_link.patch` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54/shared_link.patch?rev=1> | `de92a2cc54afbfbfafae8586205c3b2f23bb75c3066d9c4e0622daf3b9ca7a50` |
| `upstream.xml` | <https://api.opensuse.org/public/source/SUSE:SLFO:Main/lua54?rev=1> | `0022af4b7c1942979ecb99a4c78833c685e7aea5be27867160724027b885fd3b` |

### `leap16-backports`

OBS source revision **42**, package version **16**; form **M**, license: `not established / not applicable`.

Manifest plus flavor metadata; no source redistribution.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_multibuild` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/0Backports/_multibuild?rev=42> | `5571e9c582e5d573767241ac7edb75d2e0c2d8a22e39cdc87a7855a55f30df0c` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/0Backports?rev=42> | `91f40c610e38ab9d4653370446d55f7efca082db700e75c20311e569ce2e1691` |

### `leap16-2048-cli`

OBS source revision **1**, package version **0.9.1+git.20181118**; form **B**, license: `MIT`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/2048-cli-0.9.1+git.20181118.tar.xz` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/2048-cli-0.9.1%2Bgit.20181118.tar.xz?rev=1> | `ae04faa8e9320bc2b086a8ac48920b3311a58913f80800e910e46d15c50e4667` |
| `files/2048-cli-link-against-correct-curses-lib.patch` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/2048-cli-link-against-correct-curses-lib.patch?rev=1> | `63db9586bce6541304c27754cab1ff9a01396c910dcff90b0400968ff08bd5b2` |
| `files/2048-cli-use-proper-gettext-header.patch` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/2048-cli-use-proper-gettext-header.patch?rev=1> | `0a09dfd91ed4872e01f96a5d0f873b954608ce4dc9b05e015e411ec2d8aacd83` |
| `files/2048-cli.changes` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/2048-cli.changes?rev=1> | `1b12d11a462f8a1f15e6ef9993f0b035af53f3be94cc88781d1c9bf6bf609746` |
| `files/2048-cli.spec` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/2048-cli.spec?rev=1> | `b008cf579bd5e174c2a625d37ef02ce8ab3662c0e4e2ebf4cc09d48ad06b49aa` |
| `files/_scmsync.obsinfo` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/_scmsync.obsinfo?rev=1> | `ce83eec0dfb1caa77086041c0a91dd4dd3be98da0c9f8c76c784be5b650e5a57` |
| `files/_service` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/_service?rev=1> | `d0677b8098d2b9d82272f42a9c566c682a3bade922b886bd0116edd59b45a5fa` |
| `files/_servicedata` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/_servicedata?rev=1> | `490759bf511f7409633d5ef02a6db5f32e8747d3c6b7d8b88edb70cadfafaa45` |
| `files/build.specials.obscpio` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli/build.specials.obscpio?rev=1> | `a4894042ece9fb939088761fa6e4b6789922524dc63e07b57079c833fd0f9cdf` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/2048-cli?rev=1> | `c240183401e8d958e560b21a6704101a0eec87356ca1b56ec29e432498613d96` |

### `leap16-patchinfo-packagehub-11`

OBS source revision **1**, package version **OBS revision 1**; form **M**, license: `not established / not applicable`.

Retains the Package Hub incident metadata with both Bugzilla and CVE issue entries.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_patchinfo` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/patchinfo.20251016111300220521.93181000773252/_patchinfo?rev=1> | `31bd20e2fd91a756b4f7b6fc50b9fe8833b926b5e9e66d186edf725997f67690` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/patchinfo.20251016111300220521.93181000773252?rev=1> | `c7074c9f35a892b31fc42d1a765f6a91f65ead662f50dceb9fe93e431d7a43af` |

### `leap16-patchinfo-packagehub-single`

OBS source revision **2**, package version **OBS revision 2**; form **M**, license: `not established / not applicable`.

Retains the Package Hub incident metadata with a Bugzilla issue entry.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_patchinfo` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/patchinfo.20251020125830692820.93181000773252/_patchinfo?rev=2> | `d18155695948ce2f7237ac6d21febfa0e9c3095fae806d9a871569500cca2dbf` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Leap:16.0/patchinfo.20251020125830692820.93181000773252?rev=2> | `6899bcbb2aa909254d7a0212453335e19856dfa2b42d86d74b73022660afbe5f` |

### `factory-obs-service-tar-scm`

OBS source revision **92**, package version **0.12.4**; form **M**, license: `GPL-2.0-or-later`.

Manifest plus OBS service/multibuild metadata. The service package itself is GPL.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_multibuild` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-tar_scm/_multibuild?rev=92> | `72d3f0fbd466b92dff73dbb96d59bbe726497a982d3e3c71ebb6cb20070247d1` |
| `metadata/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-tar_scm/_service?rev=92> | `b516b91ab5743d0b166a6193705e1dcf11f08994297fe38ddefb5d4f7066ca96` |
| `metadata/_servicedata` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-tar_scm/_servicedata?rev=92> | `2243d5b4acb26528af65e10c9b2da9412f9fcc35940485765486c66355021e04` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-tar_scm?rev=92> | `2af727260d19cfd041adf98afe34e62df681105d6ec870b79b7378f3de78f5d5` |

### `factory-obs-service-refresh-patches`

OBS source revision **13**, package version **0.3.9+git.1625238904.d59f20e**; form **B**, license: `Apache-2.0`.

The same spec uses the older `ASL 2.0` label on a conditional branch and `Apache-2.0` elsewhere; both refer to Apache License 2.0.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches/_service?rev=13> | `c936eabaaaed3862dbd1094ceed4d6ca02158abc3a339dfdae64d259aa5bb9ef` |
| `files/_servicedata` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches/_servicedata?rev=13> | `ca7aeb2f9cd08db9c9b408b206b3d7d95c4e766b5390578a1bd3e7bf6a6078c3` |
| `files/obs-service-refresh_patches-0.3.9+git.1625238904.d59f20e.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches/obs-service-refresh_patches-0.3.9%2Bgit.1625238904.d59f20e.tar.gz?rev=13> | `8440cf45428671f61e966fc105c01be7789c321c50835c728a8ffdb851b2cd31` |
| `files/obs-service-refresh_patches.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches/obs-service-refresh_patches.changes?rev=13> | `2fac2dc5cf178b0aca2ddc406c01771b20b309a10ca0302e151f8b8deba146b6` |
| `files/obs-service-refresh_patches.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches/obs-service-refresh_patches.spec?rev=13> | `e44edb61b081e5ff8f8032b0625c35b43cfa4c37051f096049d089c45ba7b05e` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/obs-service-refresh_patches?rev=13> | `e4e8e2f85857d4960279ea851202b44a6f32a657d7bc96742ee0f95c207a036a` |

### `factory-git-lfs`

OBS source revision **23**, package version **3.8.1**; form **M**, license: `MIT`.

Manifest plus service metadata: the 3,499,020-byte obscpio and the 1,303,944-byte vendor archive each exceed the per-file cap.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `metadata/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/git-lfs/_service?rev=23> | `901f7f9a42ccbf0d3270b0e83257e11d99e42f5f7215cbda03da7cd359e768b8` |
| `metadata/git-lfs.obsinfo` | <https://api.opensuse.org/public/source/openSUSE:Factory/git-lfs/git-lfs.obsinfo?rev=23> | `b63273b991cbe5642423dc593cacf4043f7fa699d300aac1d44a9756fb40cce2` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/git-lfs?rev=23> | `db203f41f1214ee6c8a87bb031d5b91bbf0aba267c68e909e42fd5f4f9ee0836` |

### `factory-python-requests`

OBS source revision **94**, package version **2.34.2**; form **B**, license: `Apache-2.0`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_multibuild` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests/_multibuild?rev=94> | `2a7539533b426c4edeace3a2ee073fdd5476069b7351a1c210163afde73846ab` |
| `files/fix-chardet-RequestsDependencyWarning.patch` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests/fix-chardet-RequestsDependencyWarning.patch?rev=94> | `ec37dc0e68f4794a64a47e7cc8cf692f5c3c9c5ec30747e4aacb0cb40b1fa2c7` |
| `files/python-requests.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests/python-requests.changes?rev=94> | `6ae56008e79f2bca6d549fcbd6007261c2f7af38759d4b008016ab20e237a14e` |
| `files/python-requests.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests/python-requests.spec?rev=94> | `d04fa76455b5f2c4e5c6b391f41b9812f04115db9fcb014d97387d40f0cba9ee` |
| `files/requests-2.34.2.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests/requests-2.34.2.tar.gz?rev=94> | `f288924cae4e29463698d6d60bc6a4da69c89185ad1e0bcc4104f584e960b9ed` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/python-requests?rev=94> | `73f2b593958d42d5bcbfa02c338660c1da53e53b26c947af175fdc192f6ffa73` |

### `python-requests-branch`

OBS source revision **210**, package version **2.34.2**; form **B**, license: `Apache-2.0`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests?expand=1&rev=210&linkrev=base> | `9464cdf0538338ca4e205b6edb0db267b4a4728a306be9abedd7d2377b9fb842` |
| `files/_link` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/_link?rev=210&linkrev=base> | `ce53088d4bfd3ab7183bbddf4b6514cb38c5ede7625edfdcb292076ccdd387ef` |
| `files/_multibuild` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/_multibuild?rev=210&linkrev=base> | `2a7539533b426c4edeace3a2ee073fdd5476069b7351a1c210163afde73846ab` |
| `files/fix-chardet-RequestsDependencyWarning.patch` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/fix-chardet-RequestsDependencyWarning.patch?rev=210&linkrev=base> | `ec37dc0e68f4794a64a47e7cc8cf692f5c3c9c5ec30747e4aacb0cb40b1fa2c7` |
| `files/python-requests.changes` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/python-requests.changes?rev=210&linkrev=base> | `6ae56008e79f2bca6d549fcbd6007261c2f7af38759d4b008016ab20e237a14e` |
| `files/python-requests.spec` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/python-requests.spec?rev=210&linkrev=base> | `d04fa76455b5f2c4e5c6b391f41b9812f04115db9fcb014d97387d40f0cba9ee` |
| `files/requests-2.34.2.tar.gz` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests/requests-2.34.2.tar.gz?rev=210&linkrev=base> | `f288924cae4e29463698d6d60bc6a4da69c89185ad1e0bcc4104f584e960b9ed` |
| `upstream.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-requests?rev=210&linkrev=base> | `e64c6d191e8fad596303c1a6639f71fe1c251d8ef9e360086532fcce7c3503fc` |

### `python-six-branch`

OBS source revision **97**, package version **1.17.0**; form **B**, license: `MIT`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-six?expand=1&rev=97&linkrev=base> | `0a9ee1339798fd8536460ae63be9fc32fde1720e1b37e7a39c638297ab1d6b24` |
| `files/_link` | <https://api.opensuse.org/public/source/devel:languages:python/python-six/_link?rev=97&linkrev=base> | `29a697c2b03026053ae3aad8ce6b21e4ff3dff7c1790d63d433a5edef3797d33` |
| `files/_multibuild` | <https://api.opensuse.org/public/source/devel:languages:python/python-six/_multibuild?rev=97&linkrev=base> | `2a7539533b426c4edeace3a2ee073fdd5476069b7351a1c210163afde73846ab` |
| `files/python-six.changes` | <https://api.opensuse.org/public/source/devel:languages:python/python-six/python-six.changes?rev=97&linkrev=base> | `757c33a9a833873a872fb060f835761f0f7cc87e911bf28f05514bd071b5c26b` |
| `files/python-six.spec` | <https://api.opensuse.org/public/source/devel:languages:python/python-six/python-six.spec?rev=97&linkrev=base> | `ed2e5b2a2188c5ff812761df51e683576b2ff0ec36d3905489f3b2e017d6ed34` |
| `files/six-1.17.0.tar.gz` | <https://api.opensuse.org/public/source/devel:languages:python/python-six/six-1.17.0.tar.gz?rev=97&linkrev=base> | `ff70335d468e7eb6ec65b95b99d3a2836546063f63acc5171de367e834932a81` |
| `upstream.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-six?rev=97&linkrev=base> | `81b5bc33b315cd8420282d74929c929165064ccde4d4683cc275f85adbcf67de` |

### `python-iniconfig-branch`

OBS source revision **28**, package version **2.3.1**; form **B**, license: `MIT`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig?expand=1&rev=28&linkrev=base> | `1f54b25436089a3478b42b17761009d656f64e2de3d02a19e6b372131ebeb00d` |
| `files/_link` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/_link?rev=28&linkrev=base> | `a1d1faf31f3acbf3b9b30694b4727d08a5792b8421278d5744f0625aae061ed0` |
| `files/_multibuild` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/_multibuild?rev=28&linkrev=base> | `2a7539533b426c4edeace3a2ee073fdd5476069b7351a1c210163afde73846ab` |
| `files/iniconfig-2.3.1-tests.tar.gz` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/iniconfig-2.3.1-tests.tar.gz?rev=28&linkrev=base> | `1dbb0a0b9cfc25fff72ef152d8b10b9c59373e02bcc02189dbc19ab661c385c1` |
| `files/iniconfig-2.3.1.tar.gz` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/iniconfig-2.3.1.tar.gz?rev=28&linkrev=base> | `67f4b9c50da0dedf52af349e7749a80a9057a5031199791b906c3bb3ae878960` |
| `files/python-iniconfig.changes` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/python-iniconfig.changes?rev=28&linkrev=base> | `ee25ff9195ab3b870a5bf151efb6f27266e9a84a0cd3226768f31fa34317ffee` |
| `files/python-iniconfig.spec` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig/python-iniconfig.spec?rev=28&linkrev=base> | `26035a28fa8184711a4f6528be81ddab73a37986e40e2ae014f598f681df8f65` |
| `upstream.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-iniconfig?rev=28&linkrev=base> | `8d4d86b23370646bf8eea315e0b320983941749fa4aa0b15b58e2c93be732457` |

### `python-pyyaml-branch`

OBS source revision **72**, package version **6.0.4**; form **B**, license: `MIT`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML?expand=1&rev=72&linkrev=base> | `5decf1a31c27adfe2050efa9ca49b12cd31101526fbd9a66cb9d87109115d086` |
| `files/_link` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML/_link?rev=72&linkrev=base> | `c4fd4226d7df54e940088e344e40a3c1268a1f13f64fc26954ef35716efc985d` |
| `files/python-PyYAML.changes` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML/python-PyYAML.changes?rev=72&linkrev=base> | `c8d6fb47732e6558fcb1f858c89debee9f589dedaf78081fbdaad97a8ab290b5` |
| `files/python-PyYAML.spec` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML/python-PyYAML.spec?rev=72&linkrev=base> | `e7af81ed7babdf9bdfb6309171d057d919a6a66ea21ff1d5aebc7ff41bd7a928` |
| `files/pyyaml-6.0.4.tar.gz` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML/pyyaml-6.0.4.tar.gz?rev=72&linkrev=base> | `e24bf71af8a432d7808fabff134d38dfe16d3cbb41f2873bb4b1e42422de0a1a` |
| `upstream.xml` | <https://api.opensuse.org/public/source/devel:languages:python/python-PyYAML?rev=72&linkrev=base> | `4f7eb1f2d417d46cf2b81d8e774ecdf889b264993186853fd2d83b0e1e32416b` |

### `factory-arm-product-apply`

OBS source revision **11**, package version **OBS revision 11**; form **M**, license: `not established / not applicable`.

Real ARM project configuration apply link; no independently verified allowlisted license for `project.diff` or the linked product files. Only `_link` operation metadata retained.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory:ARM/0openSUSE?expand=1&rev=11&linkrev=base> | `4cef59ec210edde245a4d249f880e83523e569394202af39a5b5f91da173d478` |
| `metadata/_link` | <https://api.opensuse.org/public/source/openSUSE:Factory:ARM/0openSUSE/_link?rev=11&linkrev=base> | `995ddee9a2857a2bfc3557e20c0b044293a5ad17c191676ad08470011f81e355` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory:ARM/0openSUSE?rev=11&linkrev=base> | `0fcd40bf8b6fe13e98756172d4650d004a715a99441cecbdb433667b109f46c2` |

### `wayland-swaylock`

OBS source revision **38**, package version **1.8.6**; form **B**, license: `MIT`.

Manual OBS source service output. The cpio contains the original MIT `LICENSE`; package target is Factory `swaylock`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock?expand=1&rev=38&linkrev=base> | `4f64bdbec5347376c8ff5e5b29a272a2cb7508e44259e158da25611bd1ff5e50` |
| `files/_link` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/_link?rev=38&linkrev=base> | `ee6eef8a357fa28177ecfe542c2584cf55effb69a7a4f9b6eefa6e70da1ceb83` |
| `files/_service` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/_service?rev=38&linkrev=base> | `47d1318a6293ab5c5be77a5aa13f2ba733b0446633746bc181c0355844dd868d` |
| `files/_servicedata` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/_servicedata?rev=38&linkrev=base> | `fd5b2496b2499dd60434f6ef95997733d3763b95e984729fa2bb374f757cee6c` |
| `files/swaylock-1.8.6.obscpio` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/swaylock-1.8.6.obscpio?rev=38&linkrev=base> | `20e87dd09e5b99decdea642da512d1a9ffe60122eff3a3ee167d95a350be4033` |
| `files/swaylock.changes` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/swaylock.changes?rev=38&linkrev=base> | `7ebfb83ad7f90b47b852260f119270cfeaf6fef060c64e6f3b5358d4d1ff2605` |
| `files/swaylock.obsinfo` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/swaylock.obsinfo?rev=38&linkrev=base> | `656bcaf5b6a40ff93b91e9ae980041548197e8a1bd5adfc502fdc866971bd882` |
| `files/swaylock.spec` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock/swaylock.spec?rev=38&linkrev=base> | `ab2b5bf7a16bba46a54a744bfc71dba94a20f0d4268a52e4fcb53c9c53c3ed46` |
| `upstream.xml` | <https://api.opensuse.org/public/source/X11:Wayland/swaylock?rev=38&linkrev=base> | `a2978328fde63cef48e2080fbc5ec0162b466d77b97099f36b5ce6c0d21a20b2` |

### `wayland-cage`

OBS source revision **41**, package version **0.3.1**; form **B**, license: `MIT`.

Manual OBS source service output. The cpio contains the original MIT `LICENSE`; package target is Factory `cage`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/X11:Wayland/cage?expand=1&rev=41&linkrev=base> | `b4780fd723e559015be06f2dbe0335e0d69f35f7bce58d3776676f181ee83079` |
| `files/_link` | <https://api.opensuse.org/public/source/X11:Wayland/cage/_link?rev=41&linkrev=base> | `9621808fc3c32b920a3542cd189976625689439a6172dd1af887509137252d8c` |
| `files/_service` | <https://api.opensuse.org/public/source/X11:Wayland/cage/_service?rev=41&linkrev=base> | `e5981c0cec464aa6354b86b4e1f1cb77d2009ab0d21ebb07eb728ae65593e5f8` |
| `files/_servicedata` | <https://api.opensuse.org/public/source/X11:Wayland/cage/_servicedata?rev=41&linkrev=base> | `fa7d6bec9d39683e65d32a13165978e3b5ff5cf4e74f05bdb06ef79920a951a2` |
| `files/cage-0.3.1.obscpio` | <https://api.opensuse.org/public/source/X11:Wayland/cage/cage-0.3.1.obscpio?rev=41&linkrev=base> | `fbb0595faf626dd577c466be7b07667feb5967c7080ea3124e150935eebc44aa` |
| `files/cage.changes` | <https://api.opensuse.org/public/source/X11:Wayland/cage/cage.changes?rev=41&linkrev=base> | `ca5fb64670c643b16046f5eaee9740d4aef444b773200f6b6899b342d4fb417f` |
| `files/cage.obsinfo` | <https://api.opensuse.org/public/source/X11:Wayland/cage/cage.obsinfo?rev=41&linkrev=base> | `2b279bb3e4e513240964cbd7d1fdb2603735ab879361948f828bc8e8eab11238` |
| `files/cage.spec` | <https://api.opensuse.org/public/source/X11:Wayland/cage/cage.spec?rev=41&linkrev=base> | `945ff62a4bcc0c266e9704ac096d85e07a9ce528c717984803c2c73ab34917f3` |
| `upstream.xml` | <https://api.opensuse.org/public/source/X11:Wayland/cage?rev=41&linkrev=base> | `fcca09b6cdcf7007c8b544cadbf619845229e7d9d8354ec93ecce488ffae4687` |

### `factory-benchmark-1-5-5`

OBS source revision **18**, package version **1.5.5**; form **B**, license: `Apache-2.0`.

Historical Apache-2.0 obs_scm payload with its license inside the archive. Later revisions can exceed the cap.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/_service?rev=18> | `d321c1bb5adc8d2a79bcba6fcf5911bb575d0900b2731bbf4fe45bd09e1a73d1` |
| `files/_servicedata` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/_servicedata?rev=18> | `6d3206d21d82342f1403621dedb84352a23ff257ee651e00a0887fd1e80741cb` |
| `files/benchmark-1.5.5.obscpio` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/benchmark-1.5.5.obscpio?rev=18> | `d3b936793367e37aa0b6529f3407bb7de63ac7d380a07e5a8ed4044224d273af` |
| `files/benchmark.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/benchmark.changes?rev=18> | `1e0146df84dd2fe3b03329b547680dd266c32d365106fbc2867b1b1e402dc595` |
| `files/benchmark.obsinfo` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/benchmark.obsinfo?rev=18> | `9227cbde76212467734dd6975cbd9f35d28209392f90c1ee7e4d8703ae2ddf13` |
| `files/benchmark.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark/benchmark.spec?rev=18> | `ac9f191c3e1164bae2b83987ab53e83f1a7fe2346ce6560002ab8a03358a6556` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/benchmark?rev=18> | `86d83aaba41d6c02b6adab31b6e2cdccf775d0b5d0eee8121bc2f1c2a387c309` |

### `factory-inih`

OBS source revision **13**, package version **63**; form **B**, license: `BSD-3-Clause`.

Genuine `download_files`-only authored `_service` in manual mode; source archive contains the BSD-3-Clause license.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih/_service?rev=13> | `0f1da347e161d61c8089b2f86faf83531870e6e8216a72ef066e764155681a25` |
| `files/inih-r63.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih/inih-r63.tar.gz?rev=13> | `5d7967de62c5bfdc4f9f5ab06ce44c9e498bae021c7dac5792c0696e76aa9963` |
| `files/inih-tests-run.sh` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih/inih-tests-run.sh?rev=13> | `a6d0fe8a3b71fafa055ec42d5534f1b7c62e5c5c2b52dd9f370140439e6e8f7c` |
| `files/inih.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih/inih.changes?rev=13> | `6927a5a3ac4228462c8bc499de37fa152d43c70592d6c27e8b479808256ccb9d` |
| `files/inih.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih/inih.spec?rev=13> | `9a84aeca04a7cad236ba1fa0550e50f0779d43685c287a42414248bf61e73753` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/inih?rev=13> | `880702d4547a90730a5238e677ca70be552b1c502a3c97ee4f585effc10db768` |

### `factory-x11docker`

OBS source revision **1**, package version **7.8.0**; form **B**, license: `MIT`.

Genuine `download_files` and `verify_file` authored `_service` in manual mode; source archive contains the MIT license.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/_service` | <https://api.opensuse.org/public/source/openSUSE:Factory/x11docker/_service?rev=1> | `ed0fba3a0606abc75f856455603aa52c3d36311a050d6d7b024f25c6d9828118` |
| `files/x11docker-7.8.0.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Factory/x11docker/x11docker-7.8.0.tar.gz?rev=1> | `32c20e7ca17d6e394656e9b1d86e5f813be5b7347cd39a4635060b6be4513e47` |
| `files/x11docker.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/x11docker/x11docker.changes?rev=1> | `f7667f7e08c0fd3d977d62da692b961bea1a504131cf2b9e9e01829358ab26f1` |
| `files/x11docker.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/x11docker/x11docker.spec?rev=1> | `9ebeba5a8f50bb40fe8b0a552a02040ef4b12daf0373c5b9d791c137e637c091` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/x11docker?rev=1> | `d94bc78442ad19e88fee128106ed5565ba2d8eb65dfec96c396c6c6c02152a30` |

### `leap151-python-six`

OBS source revision **3**, package version **1.11.0**; form **B**, license: `MIT`.

MIT target for the apply/delete sample. Its rev 3 srcmd5 is the exact baserev declared by that link.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/python-six-doc.changes` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six/python-six-doc.changes?rev=3> | `07be99950fd5114d3e82552b5d92ddee315b9e7336c15d98f15e3bba6b5f966f` |
| `files/python-six-doc.spec` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six/python-six-doc.spec?rev=3> | `063c7ec0d079742240cb3d8fd0d5f49171f387b1014a430577f92c7c9ace991e` |
| `files/python-six.changes` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six/python-six.changes?rev=3> | `0f1847171b40330eb7992c64bdeba0b2ebe493e02963a6487f55923f68781f83` |
| `files/python-six.spec` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six/python-six.spec?rev=3> | `39d772143ba8ce7e0a730ceaffaff7c4c4c8cdc192b414f497f5fcf4196bb01f` |
| `files/six-1.11.0.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six/six-1.11.0.tar.gz?rev=3> | `70e8a77beed4562e7f14fe23a786b54f6296e34344c23bc42f07b15018ff98e9` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Leap:15.1/python-six?rev=3> | `0c4ea4811973331f6d20075cdff6621096f70f3f5b3cbbcc0e279b1687844388` |

### `tools-python-six-operations`

OBS source revision **2**, package version **1.10.0**; form **B**, license: `MIT`.

MIT verified in both source archive LICENSEs and both pinned [expanded](https://api.opensuse.org/public/source/openSUSE:Tools/python-six?expand=1&rev=945cd4d60942fccc24caa2fa0c35518b&linkrev=base) specs. The raw link has no `_service` file but the server also records a service run on it. `expanded.xml` is pinned to the **link-only** xsrcmd5, not the result of running that service and then applying the link.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:Tools/python-six?expand=1&rev=945cd4d60942fccc24caa2fa0c35518b&linkrev=base> | `008a9338da1a93b32cad531bf9732c269ab5910d62535d18be20b71cb6ed1ef8` |
| `files/_link` | <https://api.opensuse.org/public/source/openSUSE:Tools/python-six/_link?rev=2&linkrev=base> | `160e9937f5e1f7d9d40c934826265b05a134a494779186d50a1c4652b5ff009d` |
| `files/project.diff` | <https://api.opensuse.org/public/source/openSUSE:Tools/python-six/project.diff?rev=2&linkrev=base> | `7bdd150460851f608ff8dff8b26f610813a58c0bc5397dfaf9a1fccd9d52b68d` |
| `files/six-1.10.0.tar.gz` | <https://api.opensuse.org/public/source/openSUSE:Tools/python-six/six-1.10.0.tar.gz?rev=2&linkrev=base> | `105f8d68616f8248e24bf0e9372ef04d3cc10104f1980f54d57b2ce73a5ad56a` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Tools/python-six?rev=2&linkrev=base> | `51ce3e20d334f13fe11cfd61f164193fc1d898874e21536dabc9dbe8814119bf` |

### `opensuse114-glibc-i686-topadd`

OBS source revision **1**, package version **2.11.3**; form **M**, license: `GPL-2.0-or-later AND LGPL-2.1-or-later`.

Only the real textual `_link` operation metadata is retained. The [target spec](https://api.opensuse.org/public/source/openSUSE:11.4:Update/glibc.613/glibc.spec?rev=79e6c91c0d749c706a5f47f81e2dd700) and all patched GPL/LGPL package bytes are excluded.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:11.4:Update/glibc.i686.613?expand=1&rev=1&linkrev=79e6c91c0d749c706a5f47f81e2dd700> | `8b39054b8a75c7655b26f4b8585ed8a68ed0c669173bc34af6df0ee64155b179` |
| `metadata/_link` | <https://api.opensuse.org/public/source/openSUSE:11.4:Update/glibc.i686.613/_link?rev=1&linkrev=79e6c91c0d749c706a5f47f81e2dd700> | `77f2062a98750e5feecda4eb75250cbf0a53b848e90090f5f1f5cc73de72cbb6` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:11.4:Update/glibc.i686.613?rev=1&linkrev=79e6c91c0d749c706a5f47f81e2dd700> | `80f0f665d6cd7338a47950c21ea2f117193d50596ff7a101daa9d3e50590b728` |

### `openqa-isotovideo-service`

OBS source revision **7**, package version **OBS revision 7**; form **M**, license: `not established / not applicable`.

Manifest cassette for a server-generated Dockerfile; its bytes were not retained because a package-level allowlisted license was not established.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/devel:openQA/isotovideo-qemu-kvm?expand=1&rev=0c73356c7a2a95a99d78d44448783947> | `dc049c04042b322f3fa029550817d58eb170b71b7cd36271c345e45e010b0ba6` |
| `metadata/_service` | <https://api.opensuse.org/public/source/devel:openQA/isotovideo-qemu-kvm/_service?rev=7> | `f4568ee38410e27c45c391c57ef9d644dcf6d76bb575c8ec39d4d9c6ca450b4e` |
| `upstream.xml` | <https://api.opensuse.org/public/source/devel:openQA/isotovideo-qemu-kvm?rev=7> | `f1016d83ee184d8978edcb4bafc0f6183f44e4cc1d33ef71524330943f24060e` |

### `infra-asknot-ng-service`

OBS source revision **3**, package version **20220902.37b45c2**; form **M**, license: `GPL-3.0-only`.

Manifest cassette for server-generated tarball and versioned spec; no GPL payload retained.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/asknot-ng?expand=1&rev=8c065b755a9c20e9117fb4161dedca50> | `6ad4b671a316f50c1ba2a6c58aa6572a560bce65c6778b14415ad9bdab529ecd` |
| `metadata/_service` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/asknot-ng/_service?rev=3> | `48ccd620e7f55f922f4a6d32162df728f1c1c3d38821cc5239663e3aeceed53a` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/asknot-ng?rev=3> | `949ca0c989b5de77fc697b51f27bc2365a1e0cd8bede3a3ed208090b485a03b7` |

### `infra-authorized-exec-service`

OBS source revision **2**, package version **1.2.1**; form **M**, license: `EUPL-1.2`.

Manifest cassette for server-extracted and server-versioned specs. No EUPL payload retained.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/authorized-exec?expand=1&rev=65316cca0c18de048fafddea5dbe5fe7> | `203de3ea5066017603d90da9f01e06998d0a3046b17b7ced00b0b18038f5dd01` |
| `metadata/_service` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/authorized-exec/_service?rev=2> | `14a370353a9b305b24318b62df97ef55f51dd41e5ac42e58324c7c2f8720b54d` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/authorized-exec?rev=2> | `15b7caef5edba39e11b74a756bcf00f4ddba76aa0f6f60fa9aa47901006be12e` |

### `infra-buddycheck-service`

OBS source revision **1**, package version **1.2**; form **M**, license: `EUPL-1.2`.

Manifest cassette for a server-extracted spec. No EUPL payload retained.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/buddycheck?expand=1&rev=631685b75d10bd02df172011735042a2> | `7408b1fe45c567f65d77696743ecde9ef44ab1b746bee2835f151c99def790bb` |
| `metadata/_service` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/buddycheck/_service?rev=1> | `afe99ff5b97a225b17dc0d1d18292844d187ff0d81c149906daa5cd90a57aa40` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:infrastructure/buddycheck?rev=1> | `e0067e74aa21b567af7fe2054f3bd78bacf43bc4eb3b6027e81ea91caa90fcff` |

### `appimagekit-service`

OBS source revision **2**, package version **0**; form **M**, license: `MIT`.

The generated 116-byte `.obsinfo` is retained from the expanded source revision. The generated archive is 1,248,268 bytes and excluded. Version `0` is the recorded OBS/spec version; the generated metadata names `7.1487525293.b18328a`.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `expanded.xml` | <https://api.opensuse.org/public/source/home:adrianSuSE/AppImageKit?expand=1&rev=aee6b1285a444e9c8937b7ef50ea3e9e> | `6e59cee84d6b4f8e368eb3563414a168bb7b9785307f9bf3e6f388a339730e9a` |
| `metadata/_service` | <https://api.opensuse.org/public/source/home:adrianSuSE/AppImageKit/_service?rev=2> | `c3dc48be96676b3a8f114696ec5968b63dd0d663b3907323b2467a6d22376dd0` |
| `metadata/expanded/_service:obs_scm:AppImageKit.obsinfo` | <https://api.opensuse.org/public/source/home:adrianSuSE/AppImageKit/_service%3Aobs_scm%3AAppImageKit.obsinfo?rev=aee6b1285a444e9c8937b7ef50ea3e9e> | `a8699708a727d45abb248e4b962b449e1f724e0db63f2ad886888a9b5cdbbd72` |
| `upstream.xml` | <https://api.opensuse.org/public/source/home:adrianSuSE/AppImageKit?rev=2> | `9901d368954b6ad2688dc908dd96396a35f4feaab49277db4a8244048cc3d528` |

### `factory-sffview-r1`

OBS source revision **1**, package version **0.4**; form **B**, license: `MIT`.

Non-UTF-8 spec with a literal Latin-1 `0xE4`. The historical `X11/MIT` label is normalized to MIT from the explicit [rev 22 SPDX declaration](https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview.spec?rev=22) on the same archive (MD5 `f5bf69eff00d943d478aa3c46f7ffa10`); its `doc/copying` grants permission to use, copy, modify, distribute and sell. The old spec also states that packaging modifications inherit the underlying license.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/ready` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/ready?rev=1> | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `files/sffview-0.4.diff` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview-0.4.diff?rev=1> | `6989419060f96ab3fc23479bac13e4002e80a0df961116043a92ecdc6f8aeace` |
| `files/sffview-0.4.tar.bz2` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview-0.4.tar.bz2?rev=1> | `3fdb273d1ecbff1f189d6b30d3d3fe4c88018c4ecb996321e7374d2ed1edb8cf` |
| `files/sffview.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview.changes?rev=1> | `ac8be964e9cf9b3d44fe743899119da0892f3dee5ea4af5738fa5a8e92f00c22` |
| `files/sffview.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview.spec?rev=1> | `2592273475700fc374d24bcae1fadd3a771ae1a18867e354571a46ca8d114fe2` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview?rev=1> | `6af376f2a28cca571d90cc5c9e196e696d3f26d0602f4b5dc176b67d4de0da0c` |

### `factory-sffview-r13`

OBS source revision **13**, package version **0.4**; form **B**, license: `MIT`.

A distinct later tree with different non-UTF-8 spec and packaging bytes; not another mirror of rev 1. The historical `MIT License (or similar)` label specializes to the same MIT declaration and exact archive as rev 1; both patch files also have identical MD5s at rev 22.

| Artifact | Exact source URL | SHA-256 |
| --- | --- | --- |
| `files/sffview-0.4.diff` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview-0.4.diff?rev=13> | `ecf3bf0f0ca7ddea96019022e4e378e0a540e85cff2fd5712df7ae69977d7190` |
| `files/sffview-0.4.tar.bz2` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview-0.4.tar.bz2?rev=13> | `3fdb273d1ecbff1f189d6b30d3d3fe4c88018c4ecb996321e7374d2ed1edb8cf` |
| `files/sffview-gcc43.diff` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview-gcc43.diff?rev=13> | `e39086dd5f1fde30a2670aef21bd3c66e5b645dac0d54d58878ca77c8768cf33` |
| `files/sffview.changes` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview.changes?rev=13> | `f918773e1c8c8ff7b6e5e8a8c42e8039d3da625d515ace1b8054cb24b299fb87` |
| `files/sffview.spec` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview/sffview.spec?rev=13> | `db3b0976f3b897371df222c3219914daf6eede19edc9d8f27a3a52389a8e9d7a` |
| `upstream.xml` | <https://api.opensuse.org/public/source/openSUSE:Factory/sffview?rev=13> | `6dc0ba12ffdc068a9b5863d4116e1917b44fb218997479b8e29eec4859d8951a` |
