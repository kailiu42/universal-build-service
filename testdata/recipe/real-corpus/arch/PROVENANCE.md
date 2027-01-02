# Arch Linux PKGBUILD provenance

Whole files from official Arch Linux packaging repositories. The package install
versions and commits are recorded in the pinned [repository state](https://gitlab.archlinux.org/archlinux/packaging/state/-/tree/9b97430f5d3e75154b59ae7001c7a34274afe1a7)
(`9b97430f5d3e75154b59ae7001c7a34274afe1a7`). Recipe files are unchanged; no lines were cropped. The
packaging repositories carry the same ISC license at their listed commits
([example upstream LICENSE](https://gitlab.archlinux.org/archlinux/packaging/packages/bash/-/raw/d0a3bfddf8b56d004809597f7370ed0ba9909883/LICENSE));
its exact bytes are included as `LICENSE` (SHA-256
`7056c04df17a4e0f0bac9f787f347c9cd892cee6323d1c89528090afd0b934a3`). The software package's `license` field is separate.

`case.toml` names the recipe and target architectures. The pinned obs-build
Perl oracle ran in its networkless container; neither the shell recipes nor the
sources they refer to are executed or fetched by the oracle. From the workspace
root, regenerate with `tools/recipe-parity/oracle/regen-golden.sh --curated arch`.

| Case and exact source | State repository | Package version | SHA-256 of fixture and upstream PKGBUILD | Parser boundary |
| --- | --- | --- | --- | --- |
| [bash](https://gitlab.archlinux.org/archlinux/packaging/packages/bash/-/raw/d0a3bfddf8b56d004809597f7370ed0ba9909883/PKGBUILD) | `core-x86_64` | `5.3.20-1` | `0a3b824137ce9a3dfcf3c892b3b0568e89fab9366e443e584831fc1463966497` | conditional patch source list and variable-composed version |
| [binutils](https://gitlab.archlinux.org/archlinux/packaging/packages/binutils/-/raw/37b487a4de99e0ed9b079ede1db21fefb0926303/PKGBUILD) | `core-x86_64` | `2.47-4` | `df189ae6cbd47500f84186f2fb058c37dafbe667f063a55e4934a518080de3f4` | multiline dependencies and dynamic pkgver function |
| [curl](https://gitlab.archlinux.org/archlinux/packaging/packages/curl/-/raw/c1ba9348b9ce36871521a3b35ba6fb19f7c4e25b/PKGBUILD) | `core-x86_64` | `8.24.0-1` | `06259c7c1f0833e4c899b8b4d06e11c226a732ae0b39b5d72a4712657b1fdba0` | split package array and signed Git source |
| [dbus](https://gitlab.archlinux.org/archlinux/packaging/packages/dbus/-/raw/3d92aac6ee60cd9f5a11cf0574095ce6ef35b961/PKGBUILD) | `core-x86_64` | `1.16.6-1` | `cd0f8d086c232573696115ce5b43b1570bc93d3f1d83e60b7cdea67bcdafc613` | multiline split packages and source array |
| [gcc](https://gitlab.archlinux.org/archlinux/packaging/packages/gcc/-/raw/88968a8cfc8230b1bc70914b50ee11f52d1e7e83/PKGBUILD) | `core-x86_64` | `16.2.1+r23+gd564253eb6c8-1` | `0668b0556a7c69b7f42da12c6c595fd51ed783905ceb20cd00daf6ffed5e9291` | large split list and VCS version |
| [glibc](https://gitlab.archlinux.org/archlinux/packaging/packages/glibc/-/raw/75c99c989a63208b735d7fa0cc12139ad367ef9b/PKGBUILD) | `core-x86_64` | `2.44+r95+ga19add984c22-1` | `04aaad56bd012957137249dbabe9823d6112d27707cbd2e4c649bef4a010915a` | architecture-specific build dependencies |
| [grub](https://gitlab.archlinux.org/archlinux/packaging/packages/grub/-/raw/4b8e6002709831ea23479262f81552c5bb8e17fe/PKGBUILD) | `core-x86_64` | `2:2.16-1` | `69b18787e996921d0b7c06a4566f197e87a6076af5f279812eb072bf68ea626a` | epoch and substitution in the declared version |
| [linux](https://gitlab.archlinux.org/archlinux/packaging/packages/linux/-/raw/f3bed6e4e7b0197c5863912b2fb8704aaf35f9f5/PKGBUILD) | `core-x86_64` | `7.3.8.arch1-1` | `6e2c36ce20f93b7f431a97423139a625e3b877eafb7c9deac897b7d61bdb2b62` | pkgbase without a preamble pkgname and source_x86_64 |
| [linux-firmware](https://gitlab.archlinux.org/archlinux/packaging/packages/linux-firmware/-/raw/ee402e8a8acd140551398638c860570bf0d2256b/PKGBUILD) | `core-any` | `20261124-1` | `28e7e798a80014aa2ba96b5b69ff1a2ba295584af37d95ce2b26d1da400971b8` | architecture-independent split firmware packages |
| [llvm](https://gitlab.archlinux.org/archlinux/packaging/packages/llvm/-/raw/fa194f7a9cd845a289bb99f48aa03dd4cc174b24/PKGBUILD) | `extra-x86_64` | `23.1.5-1` | `d5566f217033ff56e84de93936dbf8f4106d205cf7857d905f8a6634002d9770` | signature brace suffix and architecture-specific dependencies |
| [mesa](https://gitlab.archlinux.org/archlinux/packaging/packages/mesa/-/raw/0f1b2c69fa402ace5f6f6b7ee12de08d1cb9a3d7/PKGBUILD) | `extra-x86_64` | `1:26.3.1-3` | `786ee0bc3e5d1d4fc43e341eef52afdcbe66110f78724ccd3fa5ca42fdc2616b` | large split and dependency arrays with named sources |
| [openssl](https://gitlab.archlinux.org/archlinux/packaging/packages/openssl/-/raw/76d7a5882578ab19715385dda8c9d629860bff8c/PKGBUILD) | `core-x86_64` | `4.1.1-1` | `9755b03067c010a5028f4b22c1e227d06e6323b2bce831018a822d6a5eed190c` | brace suffix for a detached signature |
| [pacman](https://gitlab.archlinux.org/archlinux/packaging/packages/pacman/-/raw/32de47d589d8c913be141e5fdfb85cce49ad1283/PKGBUILD) | `core-x86_64` | `7.1.0.r9.g54d9411-4` | `f7674a1d18dea3861b956692fa55674c1f49564ee3bed73280132b1ec6c4e85a` | Git source and separate runtime, check and build dependencies |
| [perl](https://gitlab.archlinux.org/archlinux/packaging/packages/perl/-/raw/b13194941ef8f0dc8314a9f8efa571030bf19b2d/PKGBUILD) | `core-x86_64` | `5.44.0-1` | `0ff7d1106c548b57e37140c5f1ad0943563e850ef01d151ea05b6fe8ba8ac81d` | version-constrained dependencies and aliased Git source |
| [python](https://gitlab.archlinux.org/archlinux/packaging/packages/python/-/raw/66c72bb784ac7de4ab1e516fc95c2d38ce2cd7e1/PKGBUILD) | `core-x86_64` | `3.14.10-1` | `7182f0b24cecd3d23970a9da4f1ed4b815ddb36138b9ecee0372654f7b32b4ea` | parameter operator in an HTTPS source and split packages |
| [rust](https://gitlab.archlinux.org/archlinux/packaging/packages/rust/-/raw/4daee4854a1a38d26516b4d58678704cd836f484/PKGBUILD) | `extra-x86_64` | `1:1.100.1-1` | `f5d1413c6822db7c28b03f794d269716b077ba8eff779f143e4a12ccb995be70` | multiple architecture-specific sources and dependency arrays |
| [sqlite](https://gitlab.archlinux.org/archlinux/packaging/packages/sqlite/-/raw/f11c8e47d78717b2a771f5399ed8c37a4cca6881/PKGBUILD) | `core-x86_64` | `3.55.0-1` | `0ddb8c6beaf1ac4470dc682b7c0623f102828e3d7f2749d2b6c5dd8f4fb59d1a` | quoted split package names and source built from version components |
| [systemd](https://gitlab.archlinux.org/archlinux/packaging/packages/systemd/-/raw/997f3b4256332d465d521a04954f6d39b54cdbfd/PKGBUILD) | `core-x86_64` | `262.2-1` | `5866a4ba79ed3f7c4086b01c8be387d66df1eef667b2d265e5ae2029a7132b17` | long split/dependency arrays and conditional preamble |
