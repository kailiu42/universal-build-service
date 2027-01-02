# Project configuration corpus

Each case has an `input.conf` and a `case.toml` listing the OBS architecture
names. `sle-15-sp7-layered` reads `base.conf` before `input.conf`. The tests
compare each architecture's full canonical configuration and diagnostics, plus
independent expansions of non-parameterized macros where `probe_macros` is
enabled. `expected.json` comes from the containerized obs-build oracle at
[20261204][build] (`a1d70618b41ab5bc2f31985ae20d9af106060745`), not from UBS.
From `crates/ubs-buildrecipe`, regenerate with
`oracle/regen-golden.sh --curated prjconf [CASE]`.

## OBS publication snapshots

These are OBS project `_config` bytes, not claims that every represented
Linux distribution uses OBS for its release builds. The links identify the
project version and exact OBS revision. No separate license was identified
for these project configs; the fixtures retain factual package/macro data
and functional directives in their source order. Crops are exact bytes at
one-based, inclusive line numbers. In particular, the Leap, SLFO and Factory
prefixes keep complete conditional blocks: repository/image modes, hardware
capability macros, and build/expand/publish flags without thousands of lines
of generated file-provider data and dependency preferences.

| Case | OBS source | Retained lines | Source SHA-256 | Fixture SHA-256 (if cropped) |
| --- | --- | --- | --- | --- |
| `almalinux-8-module` | [AlmaLinux:8 rev 1](https://api.opensuse.org/public/source/AlmaLinux:8/_config?rev=1) | 2, 5, 7–17, 19, 23 | `fdd4122b1659fc04ebebed54d8364ccc1f7602974a5d5dd66c7b85beac8dd843` | `4c867ffe4b482c255c860316702b2bd2b3bac21087e3d1a4c662d94bbdd7b7bd` |
| `almalinux-10` | [AlmaLinux:10 rev 5](https://api.opensuse.org/public/source/AlmaLinux:10/_config?rev=5) | Whole | `1835cd09cbfa3d8179d17beec0323fab8c8d1e6118f45b2fb0e34ffe09dce57a` | — |
| `arch-core` | [Arch:Core rev 1](https://api.opensuse.org/public/source/Arch:Core/_config?rev=1) | Whole | `c543d7b08b1b31d84e8266ec7f758b03341cd915a806d47dac241938d36157b6` | — |
| `centos-stream-9` | [CentOS:CentOS-9:Stream rev 5](https://api.opensuse.org/public/source/CentOS:CentOS-9:Stream/_config?rev=5) | Whole | `ca75c88e912b66f28b8e3026035abe8ae576ec21d542b13e318efbc69ae8ece0` | — |
| `debian-12` | [Debian:12 rev 1](https://api.opensuse.org/public/source/Debian:12/_config?rev=1) | 1, 4–5, 8, 10–15, 18, 20–24, 27, 39–40, 94–95, 231–238 | `6292d24bc5bfe6fb6605f66a38971fc7d0306cd87897cafef1981a6658f3ed6b` | `83e2b69f8445c754ca7f2011cd4976710d1f66ed0ef52ddfbae5b7dd0171be8d` |
| `debian-13` | [Debian:13 rev 6](https://api.opensuse.org/public/source/Debian:13/_config?rev=6) | Whole | `4137b14eb99c8dc6209a932330b2b990cce454e09e0c6ad52ece574d2a1fc620` | — |
| `factory` | [openSUSE:Factory rev 573889](https://api.opensuse.org/public/source/openSUSE:Factory/_config?rev=573889) | 1–273 | `054ca083f66ae6c53043ea6282662ccb1083c5f816146d80c0fc3a325d9a44c6` | `fdc1c7a309efc1f421ab0d6fbdcfa24221a2e4370e07ac406760b5cc0a109db6` |
| `fedora-43` | [Fedora:43 rev 7](https://api.opensuse.org/public/source/Fedora:43/_config?rev=7) | Whole | `6a29b55169e21cc8e6c5a67a6d507d7119647d110fd604c095e5360644f103ec` | — |
| `fedora-rawhide` | [Fedora:Rawhide rev 112](https://api.opensuse.org/public/source/Fedora:Rawhide/_config?rev=112) | Whole | `8cf7812913c5d2b70c2675dea779baf3c357c181b15391ca13d433a5d481659e` | — |
| `leap-16` | [openSUSE:Leap:16.0 rev 7078](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/_config?rev=7078) | 1–302 | `b2936f42759ccf7aab20e5238a0de3c67bfcdbb41e368bea35533e3ec7909156` | `48512dde06adf7628341bc564b1780d0040a3f2d1ddad15ea8ffc4d770b23b5c` |
| `openeuler-24.03-obs` | [openEuler:24.03 rev 2](https://api.opensuse.org/public/source/openEuler:24.03/_config?rev=2) | Whole | `0cda3a04346765bf5c52802ae121b353c746048871a06a0bf51fae953de762bb` | — |
| `rocky-9` | [RockyLinux:9 rev 6](https://api.opensuse.org/public/source/RockyLinux:9/_config?rev=6) | Whole | `bc69dbb894aea471f8927a64af9a07661ef84e2dd62705881dc07664cec8a2c1` | — |
| `sle-15-sp7-layered/input.conf` | [SUSE:SLE-15-SP7:GA rev 1](https://api.opensuse.org/public/source/SUSE:SLE-15-SP7:GA/_config?rev=1) | Whole | `8597f0515e307ae6a970a831c806b4d3cf4a7d22876bdd7901dccd93c7719875` | — |
| `slfo-1.2` | [SUSE:SLFO:1.2 rev 1060](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/_config?rev=1060) | 1–308 | `8769ac9462a148f0d68af78721a5eb5577f0b30716fc7afdfa2b314a33e7d16a` | `68575a9d2e42569ce727b35d8eaf245fe7f52287e68c5320ce9f1688b8683d74` |
| `slowroll` | [openSUSE:Slowroll rev 87](https://api.opensuse.org/public/source/openSUSE:Slowroll/_config?rev=87) | Whole | `6f3dfa2152a928a6d1e3953544f340dd1c881da643f9ea160b3b8514091305fe` | — |
| `ubuntu-24.04` | [Ubuntu:24.04 rev 4](https://api.opensuse.org/public/source/Ubuntu:24.04/_config?rev=4) | Whole | `e4bc576b1948a0dea32432b09cb7888431b09d42a4c3ee12395ec4bdfee9335e` | — |

## OBS distribution defaults

These files are from the openSUSE obs-build release itself, under its
[GPL version 2 or 3 terms][license]. `alpine-obs-bridge` is the official
openSUSE OBS adapter for Alpine, not an Alpine-authored project configuration.
Its source intentionally has no `Repotype` directive; this case tests it as-is.
The SLE layer keeps the base dependency rules and architecture conditions; the
GA project layer is separately identified above.

| Case | Source at obs-build 20261204 | Retained lines | Source SHA-256 | Fixture SHA-256 (if cropped) |
| --- | --- | --- | --- | --- |
| `alp` | [`configs/alp.conf`](https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/configs/alp.conf) | 1–118 | `a7fb41ac318d6e0d1a065184f924a7cd49a62aef4ef36ca8a07bc1a9cecd9734` | `ca54bd18905a03f14994f817197f37c2fec89038723afdd13c82f4ff177fe0e3` |
| `alpine-obs-bridge` | [`configs/alpine.conf`](https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/configs/alpine.conf) | Whole; matches `tests/upstream/configs/alpine.conf` | `92dff7e6117fd21cf3cd8873faa8a4296476de6e41c6478c5552cd0068440343` | — |
| `amazonlinux-2023` | [`configs/amazonlinux2023.conf`](https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/configs/amazonlinux2023.conf) | Whole | `8417c9dd8798e5fbc6db31332f4f63d43c4ad17557a2d6a2873ba3230562e8b7` | — |
| `sle-15-sp7-layered/base.conf` | [`configs/sle15.7.conf`](https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/configs/sle15.7.conf) | 1–103 | `e4aa637b7ec77d240058adf7ada8a4d99ac07087d84d07b9948617d9873ca40b` | `9647aa09041a026a4980821dd8b3dd36053f0e61b08e7962fa3fe1042d80087b` |

## openEuler 24.03 LTS SP4

The [release's official EulerMaker `everything` project configuration][euler]
is YAML, not an OBS `_config`. The separate genuine `openEuler:24.03` OBS
case above does **not** represent SP4. The SP4 source snapshot is the public
page's read-only textarea value, 131 lines, SHA-256
`803f0d30540a36e85c787d1f29e97331a6908a770dadd7104b802022631fd64f`.
No separate project-config license was identified. The factual byte excerpt
`openeuler-sp4/source-excerpt.yaml` retains lines 12–50 and 54–55
(SHA-256 `bd0c79ab6f5862ce4a8bfc2e33c50269e0a01c14876131a933e1ac9da3de825d`).

`openeuler-sp4/input.conf` is an explicitly labeled OBS projection, SHA-256
`e56263c05e01bab5a48d3a8bd8c6093137d5552d8c961c79ec4945575bcd231e`.
`preinstall` (lines 12–43) and `prefer` (44–48) map to `Preinstall:` and
`Prefer:` by joining their lists without reordering. The three selected YAML
strings (50, 54–55) are the literal lines inside `Macros:` / `:Macros` after
YAML unquoting. The other macros and EulerMaker-specific settings are not
projected. The oracle tests OBS semantics for the projected data only; it
neither reads the YAML nor evaluates EulerMaker behavior.

[build]: https://github.com/openSUSE/obs-build/tree/a1d70618b41ab5bc2f31985ae20d9af106060745
[license]: https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/COPYING
[euler]: https://eulermaker.openeuler.openatom.cn/project/config?osProject=openEuler-24.03-LTS-SP4%3Aeverything
