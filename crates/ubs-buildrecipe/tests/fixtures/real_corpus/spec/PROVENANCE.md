# RPM real-distribution corpus

The new samples are from the official OBS `openSUSE:Leap:16.0` / `SUSE:SLFO:1.2`
projects and the official `src-openeuler` packaging repositories’
`openEuler-24.03-LTS-SP4` branches. OBS links select the immutable source tree
checksum; GitCode links select the commit at the named SP4 branch when collected.
Versions below are RPM `Version-Release` values, before any `%dist` suffix.

Each new input is a byte-for-byte projection of the original ordered metadata
preamble and subpackage declarations through `%prep`. These are functional RPM
fields and packaging directives rather than redistributable full specs: prose,
ordinary comments and build/scriptlet bodies are not included. Long numbered
patch lists retain entries from both ends; their remaining entries are omitted.
No lines are rewritten or reordered. The older full OpenSC input is retained
for its licensed non-UTF-8 description. None of the recipes is built or run;
`expected.json` records only the pinned `obs-build` parser’s observable output.

With the checked-in profiles, the full inputs and excerpts return identical
values for every retained result field. Only numbered patch fields are absent
from the excerpts. Warnings can have different line numbers, and warnings from
omitted sections do not appear. Prose is outside the checked-in profiles for
the excerpts; OpenSC uses the `full` profile to check its description bytes.

| Case | Source and revision | Package version | Coverage |
| --- | --- | --- | --- |
| [`opensuse-leap16-wine`](opensuse-leap16-wine/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/wine/wine.spec?rev=0ad505d351031d066db7646dc2094e3c); OBS rev 1; srcmd5 `0ad505d351031d066db7646dc2094e3c` | `10.10-0` | The `staging` flavor overrides `Name`; RPM architecture guards change Wine and mingw build dependencies. |
| [`opensuse-leap16-virtualbox`](opensuse-leap16-virtualbox/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/virtualbox/virtualbox.spec?rev=663198f57546dee2e8e09a9d13a81266); OBS rev 3; srcmd5 `663198f57546dee2e8e09a9d13a81266` | `7.2.22-0` | Indented macro definitions select the `kmp` flavor and produce a different package and ExclusiveArch. |
| [`opensuse-leap16-gimp`](opensuse-leap16-gimp/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/gimp/gimp.spec?rev=07a1460a3787b48e3ba4c00c1da3fa14); OBS rev 17; srcmd5 `07a1460a3787b48e3ba4c00c1da3fa14` | `3.0.8-0` | Architecture-independent feature bconds, Python plugin dependencies and explicit `-n` subpackages. |
| [`opensuse-leap16-ffmpeg-4`](opensuse-leap16-ffmpeg-4/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/ffmpeg-4/ffmpeg-4.spec?rev=9ce4a5fb0823c9bd82efea8b56370c2e); OBS rev 7; srcmd5 `9ce4a5fb0823c9bd82efea8b56370c2e` | `4.4.7-0` | Codec bconds, parameterized macro definitions and separately versioned library subpackages. |
| [`opensuse-leap16-plasma6-workspace`](opensuse-leap16-plasma6-workspace/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/plasma6-workspace/plasma6-workspace.spec?rev=6777d2755fbac537d481f3fcd3a5a940); OBS rev 1; srcmd5 `6777d2755fbac537d481f3fcd3a5a940` | `6.4.2-0` | Session/theme subpackages, conditional macro defaults and many pkgconfig/CMake dependencies. |
| [`suse-slfo12-systemd`](suse-slfo12-systemd/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/systemd/systemd.spec?rev=dbad6ad591203afa4a4481f77a2b4ef0); OBS rev 7; srcmd5 `dbad6ad591203afa4a4481f77a2b4ef0` | `257.13-0` | Nested bconds, OBS `#!BuildIgnore`, explicit `-n` splits and pre/post requirements. |
| [`suse-slfo12-bash-completion`](suse-slfo12-bash-completion/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/bash-completion/bash-completion.spec?rev=e0f73818d8622d9328a4c24c802ae008); OBS rev 2; srcmd5 `e0f73818d8622d9328a4c24c802ae008` | `2.12.0-0` | With the `doc` flavor, the name and `noarch` behavior change. |
| [`suse-slfo12-postgresql17`](suse-slfo12-postgresql17/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/postgresql17/postgresql17.spec?rev=4e3ff6ac2ab40f4a1a9c6178d6e63b0f); OBS rev 6; srcmd5 `4e3ff6ac2ab40f4a1a9c6178d6e63b0f` | `17.12-0` | Arch and feature conditionals, macro-derived version, split development packages and OBS `#!BuildIgnore`. |
| [`suse-slfo12-openssl-3`](suse-slfo12-openssl-3/input.spec) | [upstream recipe](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/openssl-3/openssl-3.spec?rev=88499ff8401719f4331092e352fe2224); OBS rev 11; srcmd5 `88499ff8401719f4331092e352fe2224` | `3.5.0-0` | Conditional build requirements, high patch indices, and renamed library/FIPS subpackages. |
| [`openeuler-sp4-bash`](openeuler-sp4-bash/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/bash/raw/409ac9072912ca49df53996ab2aa5f73d4fd6c3d/bash.spec); `409ac9072912ca49df53996ab2aa5f73d4fd6c3d` | `5.2.15-21` | Mixed patch numbers, BuildRequires, and explicitly declared `devel` and `help` splits. |
| [`openeuler-sp4-glibc`](openeuler-sp4-glibc/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/glibc/raw/dacb0ffac4f921aad58bc52c40cc2df44d98ed9a/glibc.spec); `dacb0ffac4f921aad58bc52c40cc2df44d98ed9a` | `2.38-145` | Nested bootstrap and architecture test flags, epoch/EVR expansions and locale subpackages. |
| [`openeuler-sp4-httpd`](openeuler-sp4-httpd/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/httpd/raw/d9ceff855cde9138540abf011265d0492cf94129/httpd.spec); `d9ceff855cde9138540abf011265d0492cf94129` | `2.4.58-30` | Module packages with explicit `-n` names and compound build dependencies. |
| [`openeuler-sp4-openldap`](openeuler-sp4-openldap/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/openldap/raw/040c3b224b231a450af5f8726634f4b41f2ea71f/openldap.spec); `040c3b224b231a450af5f8726634f4b41f2ea71f` | `2.6.5-7` | Client/server/devel package splits, SASL dependencies and macro-based prereqs. |
| [`openeuler-sp4-postgresql`](openeuler-sp4-postgresql/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/postgresql/raw/a595021f7b81ed10f4028e336f2442dc87cfe2d5/postgresql.spec); `a595021f7b81ed10f4028e336f2442dc87cfe2d5` | `15.20-1` | JIT changes on riscv64, version macros and PL language splits. |
| [`openeuler-sp4-systemtap`](openeuler-sp4-systemtap/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/systemtap/raw/7fd10f43b05d424aca61949880921d4a8a8aa274/systemtap.spec); `7fd10f43b05d424aca61949880921d4a8a8aa274` | `5.0-5` | Arch-dependent crash/dyninst/mokutil options, architecture constraints and runtime/devel/client splits. |
| [`openeuler-sp4-elfutils`](openeuler-sp4-elfutils/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/elfutils/raw/ea1a23fc08c4cfcd147057f86515f10287c0ad87/elfutils.spec); `ea1a23fc08c4cfcd147057f86515f10287c0ad87` | `0.190-14` | Separate ELF/DWARF libraries, debuginfod tools, and conditional debuginfod requirements. |
| [`openeuler-sp4-python3`](openeuler-sp4-python3/input.spec) | [upstream recipe](https://raw.gitcode.com/src-openeuler/python3/raw/b1e414dfc7dd6e37ff19f2c5defd5cf43aba14a2/python3.spec); `b1e414dfc7dd6e37ff19f2c5defd5cf43aba14a2` | `3.11.6-49` | Optimization and valgrind conditionals and split Python executable and development packages. |
| [`suse-opensc-latin1`](suse-opensc-latin1/input.spec) | [openSUSE:Factory/opensc rev 15](https://api.opensuse.org/public/source/openSUSE:Factory/opensc/opensc.spec?rev=bca23316736213892f6502e3773d9cef); srcmd5 `bca23316736213892f6502e3773d9cef` | `0.11.9-1` | The description contains ISO-8859-1 bytes; compare the `full` profile without decoding the input as UTF-8. |

## Project configuration and flavor inputs

`case.toml` names the original recipe, base OBS package and flavor; these are parser
inputs, not suffixes inferred from the fixture directory. The default case
uses the empty build flavor. The named flavors below come from the pinned
package’s `_multibuild` manifest, which is provided as provenance only.

- `opensuse-leap16-wine/_multibuild`: [complete manifest](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/wine/_multibuild?rev=0ad505d351031d066db7646dc2094e3c), SHA-256 `a1f19cc4c895be498997d4bb593d7b30b6c29d6b343a641c6b0e133f52f888ab`.
- `opensuse-leap16-virtualbox/_multibuild`: [complete manifest](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/virtualbox/_multibuild?rev=663198f57546dee2e8e09a9d13a81266), SHA-256 `becad4512237bb6a24b4169eb62972a42b1c345d1fcfad37b47f74a4322a3ae8`.
- `suse-slfo12-bash-completion/_multibuild`: [complete manifest](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/bash-completion/_multibuild?rev=e0f73818d8622d9328a4c24c802ae008), SHA-256 `8de0cb66f4d78dc9e90be4e551a51ddfaf7080728ee5554555d54ddc3a47d4d5`.

`project.conf` is a narrow macro context for the chosen release, not a complete
project configuration. See the [existing config provenance](../PROVENANCE.md)
for origin and licensing of these release seeds.

- Leap: seed `deploy/staging/seed/prjconf` lines 2093–2094 and 2096, with a closing
  `:Macros` marker. SHA-256 `0ebc8e8399a4002bc563678bd616b4992ce9762d0087176890a4148548f9d1b4`.
- SLFO: seed `deploy/staging/seed/slfo.prjconf` lines 2132–2133 and 3777–3778,
  combining the two release macro definitions. SHA-256 `2578e12c474a97097cf5bce76e250c40f661bb9e9529c0d7f7969ca829f672ee`.
- SP4: unchanged local [EulerMaker configuration projection](../prjconf/openeuler-sp4/input.conf).
  SHA-256 `e56263c05e01bab5a48d3a8bd8c6093137d5552d8c961c79ec4945575bcd231e`.

## Exact crops

### `opensuse-leap16-wine`

- Full spec SHA-256: `73b17867d77ff5c538a20a413e783108dffdaff09798d24b72ad6be3560d9f00`.
- Fixture SHA-256: `c0c79045fd2249840975b6af554db72ef43e9df5e2e1e4bc31b0d903ad51c733`.
- Original lines retained (one-based, inclusive): 19, 21–28, 72–154, 156–163, 165–199, 201, 209, 212, 214–219, 221, 227.

### `opensuse-leap16-virtualbox`

- Full spec SHA-256: `3c58ca45109632e11b89c49d31c214c0fca331b70444b349809bd4905ffac228`.
- Fixture SHA-256: `136de518e258d0702fc3dc30fab2ab30ef53aea8b2cafe2521510ff8fbdba12b`.
- Original lines retained (one-based, inclusive): 19, 21–32, 34–37, 39–44, 47, 53–55, 58, 60–61, 63–64, 66–69, 71–81, 84–109, 111–112, 114, 116, 118, 120, 122, 124, 126, 128–132, 135–162, 164–243, 245–263, 265–273, 275–276, 284–291, 294, 296–297, 299, 302–307, 309, 312–316, 318–319, 321–325, 327, 330–334, 336–343, 345, 347, 349–355, 357–358, 360, 363–371, 373, 378–385, 387, 392–397, 399, 402–406, 408, 413, 415–416, 419, 421.

### `opensuse-leap16-gimp`

- Full spec SHA-256: `a4c2373e68ab45195fb91f7f98f2a8b80cc69868147fd78d4dd1dd4aaa42ba9c`.
- Fixture SHA-256: `b19ec0cf1f43328718c0be80782efd1de21379a22b4f336c8f8753b65a26ee69`.
- Original lines retained (one-based, inclusive): 17–20, 22–26, 29–33, 35, 37–74, 77, 79–80, 83, 85, 87–96, 98, 100–102, 104, 106, 108, 110, 112, 166, 168, 170, 172, 174–183, 185–190, 192, 195–277, 279–294, 296–302, 304, 313–315, 317–319, 321, 328–330, 332, 339–350, 354, 356–361, 366–369, 371–372, 374, 379–387, 389, 397–403, 405, 413, 415.

### `opensuse-leap16-ffmpeg-4`

- Full spec SHA-256: `2ed528fabc068b10b58ea9c834435d9e1c55c674de0504272e64317862affbfe`.
- Fixture SHA-256: `e8b29d6c04b15c58adfa695a0120f475b435c76c49eeae9cd4ef4bffdc9e035f`.
- Original lines retained (one-based, inclusive): 24–39, 42–58, 60–97, 99–105, 107–116, 120–299, 301, 305, 308, 310–316, 319–320, 322, 324, 328, 331, 333–342, 344, 351–357, 359, 365–382, 384, 392–401, 403, 407–421, 423, 429–433, 435, 440, 443, 445–455, 457, 465–470, 472, 478–486, 488, 496–498, 500, 507–514, 516, 525–528, 530, 535–543, 545, 552–555, 557, 561–569, 571, 577–580, 582, 586–594, 596, 602–611, 613, 623.

### `opensuse-leap16-plasma6-workspace`

- Full spec SHA-256: `ff140ed4d8cb2fec6c2c4185177833c4aeb16b5b684c7cf18d0611da17093f3b`.
- Fixture SHA-256: `9a1ea292e6474b21e16e3d880cb1d9dd19b80d09ec6b68d46ffe13cd5a5d6b73`.
- Original lines retained (one-based, inclusive): 20, 22, 24–26, 28, 30–44, 47–48, 50, 52, 54–57, 60–168, 170, 172, 174, 176–177, 179–189, 191–192, 194–196, 198, 200, 202, 204–206, 208, 210, 213, 215, 217, 219–220, 222–225, 227–228, 231, 233–234, 236–237, 239–242, 244–246, 248–252, 254–255, 257, 260–264, 266, 269–280, 282, 286–295, 297–299, 301–309, 311–312, 314, 318–325, 327, 331–335, 337, 340, 342.

### `suse-slfo12-systemd`

- Full spec SHA-256: `6340cf92ebe5ad3b1e3ef10c7db670506d90a888ab2571b4bf9f638c8084651d`.
- Fixture SHA-256: `558f497c240bc9719c4fc5fdb3051ab1a2cfb2ee53f66a01f1544b9c47f1d9c3`.
- Original lines retained (one-based, inclusive): 19, 21, 25–32, 34–35, 39–41, 43–45, 48–49, 51–73, 75, 78–92, 94–126, 129–132, 134–137, 140, 144–145, 147–158, 161–162, 165–166, 172–203, 205, 207–220, 235–247, 250–251, 258–261, 263, 273–286, 288, 292–298, 300, 309, 311–319, 321, 342–349, 351, 353–357, 360–363, 365–366, 368–370, 375–384, 386–402, 404, 423–431, 433, 437–442, 444, 457, 461, 463–472, 474–484, 486, 496, 498–507, 512, 514, 521, 523–529, 531–536, 538, 551, 553–564, 566–569, 571, 589, 591–596, 598, 604–606, 608–615, 617, 625, 627–632, 634, 636–638, 640–642, 644–666, 668–675, 679–704, 706, 725, 727–731, 733, 752–754, 756–760, 762, 765, 767.

### `suse-slfo12-bash-completion`

- Full spec SHA-256: `841863fed709354e51fe0b53ccac8bb92a0892e3e3f20b0a344d3e27427f396a`.
- Fixture SHA-256: `9cea8cd9287800b188098d176d09492b2602614169fb15a447617768939c3001`.
- Original lines retained (one-based, inclusive): 19, 21–28, 30–44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64, 66, 68, 70, 72, 74–84, 86–87, 90, 94–96, 98, 101, 103.

### `suse-slfo12-postgresql17`

- Full spec SHA-256: `89baa0f3d09ec46c4bc455d4eb00611b20db21883bb91c5432894dc785bf4f25`.
- Fixture SHA-256: `7bddcc8c37648fed128b649d87eae6d42fde4b011a6f32523606a76d37260f9e`.
- Original lines retained (one-based, inclusive): 19–20, 23–44, 46, 49–52, 54, 56–65, 68, 70–74, 76–84, 86–98, 100–102, 104–106, 108–134, 136–138, 140–145, 147–156, 158–164, 166–170, 172–236, 238–251, 254, 256, 268–272, 274–282, 284, 294, 296–298, 300, 309–326, 328–329, 331–339, 341–360, 362, 372, 387–402, 404, 414–419, 421, 432–449, 451, 462–467, 469, 474–479, 481, 492–499, 501, 514–520, 522, 529–535, 537, 550–556, 558, 571.

### `suse-slfo12-openssl-3`

- Full spec SHA-256: `8895945e341b1fc1cc8f489dc03a57d6a60083e84edfea32d6e847b34511b389`.
- Fixture SHA-256: `9f73d938c85820e71a22f409663a7757cf2e2b87d7f96d407f78665363e7987a`.
- Original lines retained (one-based, inclusive): 19–22, 24–27, 29–31, 33–35, 38, 40–47, 50, 52–55, 57–61, 63, 65–66, 261, 263, 265, 267, 271–280, 282, 284–289, 291, 297–300, 302–305, 307–308, 310, 312, 314, 320–327, 329, 331, 333, 337–342, 344, 347–353, 355, 359.

### `openeuler-sp4-bash`

- Full spec SHA-256: `b8d8c4a85bb1881185da8da5ea71e67115ea91dbe56b2035b371af12c3d6c3df`.
- Fixture SHA-256: `b058905425383399992a12ca2baa694c63ecede259213983e144d3511429e046`.
- Original lines retained (one-based, inclusive): 1, 3–9, 11–13, 16–19, 21, 23–25, 78–80, 82–84, 86, 88, 90, 92, 94, 101–104, 106, 109–114, 116, 119.

### `openeuler-sp4-glibc`

- Full spec SHA-256: `ca78b88143ac514b6fd385d12f9d8da4cb3d5fcc7e9d56590a6af1beba9a745b`.
- Fixture SHA-256: `cc7603548763f07de5ff3ea8c43f7aa5b12df16e919d7bfe33d6a94c18a85264`.
- Original lines retained (one-based, inclusive): 1, 3–6, 29–36, 38–42, 44–49, 51, 54, 56–64, 68–73, 75–82, 84–86, 89–96, 489–492, 494, 496–499, 501–503, 505–507, 509–511, 513–515, 517–519, 521–525, 527–529, 531, 542–544, 546–549, 551–552, 554, 567, 572–577, 590, 598–601, 603, 610–613, 615, 624–635, 637–641, 643–644, 646, 654–663, 665, 672–679, 681, 690–693, 695, 703–705, 707, 714, 716–717, 719, 722, 727–731, 733, 735, 742–746, 748, 754–756, 758, 762, 767.

### `openeuler-sp4-httpd`

- Full spec SHA-256: `de1249a6051e6c71a00a8be05489d3f23ce96d0742c5b15c5f36089de05d9dd4`.
- Fixture SHA-256: `760197518cd84afe5f968f95e0c901ba84736eacd5fe0615aa235074ce2d34ec`.
- Original lines retained (one-based, inclusive): 1–6, 8–51, 53–60, 164–167, 169–182, 184, 187–189, 191, 195–198, 200, 203–206, 208, 211–212, 214, 217–223, 225, 228–231, 233, 237–242, 244, 247–250, 252, 255–257, 259, 262.

### `openeuler-sp4-openldap`

- Full spec SHA-256: `2eaf51331670be6a633082f4aa450cff34836356f4075bab3b2431e14bd3d416`.
- Fixture SHA-256: `3fa3c3edd760670417b18d7c272b24aac0d9e6ac325bdb286e25d80cc805dc25`.
- Original lines retained (one-based, inclusive): 1, 3–17, 19–27, 29–37, 39, 48–50, 52, 60–68, 70, 78–80, 82, 91, 93.

### `openeuler-sp4-postgresql`

- Full spec SHA-256: `579258eaf02db668c1e02be4dd1846c9cac6465c6b482f617cec0c0189f5d39d`.
- Fixture SHA-256: `d6746258b2c317ef0387c8737941e2fd53d8957b580c88c72453b7eb1ca9a4d0`.
- Original lines retained (one-based, inclusive): 1–3, 5–25, 27, 29, 31–35, 39–40, 42–45, 47, 49, 51–58, 62, 67–68, 71–79, 81–91, 94, 96–98, 100–102, 104–106, 108–110, 112–114, 116–118, 120–122, 124–126, 128–130, 132–134, 136–138, 140–142, 144–146, 148, 150, 159–163, 165, 172–175, 177, 179, 185, 187–194, 196, 203–206, 208, 214–216, 218, 223–230, 232, 236–239, 241, 246–248, 250, 255–259, 261, 267–269, 271, 275, 278–286, 288, 292, 295–299, 301, 305, 308–311, 313, 317, 320–323, 325, 329, 332–336, 338, 342, 344–350, 352, 357, 359.

### `openeuler-sp4-systemtap`

- Full spec SHA-256: `3c1edefae14362beac75b481f3fe3876835b3e4749c317b7eba82ab9955f4603`.
- Fixture SHA-256: `9e59cc32c26d788f00a1998fb0824518873dfd4f2f21a8a8b0f9e69ea03002a6`.
- Original lines retained (one-based, inclusive): 1–15, 17–21, 23–29, 31–38, 40–53, 55, 57, 63–66, 68, 76–85, 87, 92–95, 97, 102–111, 113, 120–123, 125, 131–144, 146, 151–155, 157, 161–165, 167, 172–176, 178, 183–186, 188, 191.

### `openeuler-sp4-elfutils`

- Full spec SHA-256: `f466db820c52cba106d842f2d40a3e4b743c379c40a59c7fe9013f783319a355`.
- Fixture SHA-256: `75f10160c115faeaa69a959fb2e7578b522231cf72c1e6c1b6425c29f3cfe4ca`.
- Original lines retained (one-based, inclusive): 2–8, 10–15, 17–27, 29–32, 34–35, 38–41, 43–44, 46, 65–68, 70, 74–78, 80, 87–93, 95, 104–106, 108, 114–118, 120, 126–130, 132, 141–143, 145, 148–150, 152–155, 157–164, 166, 168, 174, 178, 185.

### `openeuler-sp4-python3`

- Full spec SHA-256: `57726cfd6c08546edbc340eb5f4cec33e2310b7b9c1df8e76f26af197e447e21`.
- Fixture SHA-256: `7523fae2387408161c5206c13a9e23045bb74ef845081da5f796f611f10775e1`.
- Original lines retained (one-based, inclusive): 1–3, 5–7, 9–10, 12–16, 18–19, 21–22, 24–25, 28, 30–31, 33, 35, 37–42, 44–58, 60–64, 66–69, 71–73, 75–76, 78, 80, 82–83, 85–86, 88–89, 91–96, 161–164, 166–167, 169–170, 172–178, 180–181, 183, 185, 196–201, 204–220, 222, 226–230, 232, 236–237, 239–241, 243, 248, 250.

### `suse-opensc-latin1`

Original complete file, SHA-256 `e02d6215a5552c6328d28fecc23f77405c5f9dddb8c97de0dfb699b0a184d542`. The upstream spec
header follows the pristine package license (LGPL-2.1-or-later); see the
original package’s [COPYING](../OPENSC-COPYING) and [provenance](../PROVENANCE.md).
