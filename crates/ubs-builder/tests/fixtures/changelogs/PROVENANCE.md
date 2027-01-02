# OBS changelog corpus provenance

The upstream oracle is obs-build tag `20261204`, commit
`a1d70618b41ab5bc2f31985ae20d9af106060745` (see
[`OBS_BUILD_REF`](../../../../../tools/recipe-parity/oracle/OBS_BUILD_REF)).
Run `./crates/ubs-builder/tests/fixtures/changelogs/regen.sh` from the
repository root to reproduce the goldens using the sandboxed oracle. The
normal Rust acceptance test does not need Perl or a container.

## Conversion corpus

The inputs are real OBS `.changes` data from the public source API. The `rev` query parameter pins the package source MD5; the numeric revision is listed separately. Package licenses and versions come from the spec of the same pinned source revision. For each excerpt, only complete entries outside the indicated contiguous, inclusive LF line range were deleted. Entry separators and whitespace within the retained range are byte-for-byte upstream, with no normalization or reordering. `rust1.85` is the complete file.

Each expected file is raw stdout from the pinned obs-build commit `a1d70618b41ab5bc2f31985ae20d9af106060745` (Perl `Date::Parse` 2.33 and `Time::Zone` 2.24). The temporary `fixture.spec` contains only minimal package metadata plus `%changelog`; the only sibling `.changes` file is the byte-exact input copied to `fixture.changes`. Invocation:

```sh
LC_ALL=C BUILD_DIR="$obs_build" perl "$obs_build/changelog2spec" \
    --file "$workdir/fixture.spec" > "$output.expected"
```

### Coverage and search results

The 30 inputs retain 69 entries: 16 fixtures from SUSE:SLFO:1.2 and
14 from openSUSE:Leap:16.0. Counts below are distinct retained fixtures,
not occurrences.

| Boundary | Fixtures | Notes |
| --- | ---: | --- |
| Dates before 1997 | 3 | `ncurses`, `tcsh`, `xlockmore` |
| Latin-1 or other non-UTF-8 input | 0 | No invalid UTF-8 in the fetched candidate files; no transcoding was performed. |
| Wrong weekday | 3 | `bsdiff`, `libgooglepinyin`, `llvm` |
| UTC / CET / CEST / MET / MEST | 19 / 10 / 5 / 4 / 3 | Exact tokens in entry headings |
| Literal `CETdst` / `MET DST` | 0 / 3 | `MET DST` is a different spelling, not evidence of `CETdst` support. |
| Numeric timezone offsets | 0 | No signed `HHMM` or `HH:MM` found on scanned weekday-heading lines. |
| First-zone alignment across midnight | 3 | `curl`, `dos2unix`, `xorg-x11`; later UTC timestamps cross midnight in the first entry's CET or CEST zone. |
| Missing time of day | 4 | `python-numpy`, `unzip`, `xar`, `xterm-console`; a valid calendar date is still present. |
| Literal `%` / continuation starting with `%%word` | 7 / 2 | Doubled-percent examples: `python313` and `xmlgraphics-batik`. No first nonblank body line starting with `%word` or `%%word` was found, so this does not cover the first-line-only bracketing path. |
| Body line starting with `#` and digits / star bullet | 2 / 14 | `libwebp`, `zlib-ng` for `#` and digits. |
| Out-of-order timestamps | 0 | The pinned converter issued no chronology warnings on the uncropped candidate files. |
| Zero-byte file / whitespace-only file / nonempty file with no entries / entry with no body | 0 / 0 / 0 / 0 | No candidate met any of these conditions. |
| Dash separator / equals rule in body / equals separator before first heading | 29 / 2 / 0 | `krb5-mini` and `rust1.85` have body rules, not leading equals separators. |
| Date-like body text / quoted RPM-style heading | 6 / 3 | The latter are `openssh`, `xmlrpc-c`, and `libserf`. `SDL3` instead quotes a complete SUSE heading. |
| Fedora reference / identifiable quotation from a Fedora changelog | 3 / 0 | References are in `xfig`, `hdf5`, and `libgooglepinyin`; none is a quoted Fedora entry. |

Discovery checked 3,632 public OBS package directories (1,822 SLFO and
1,810 Leap) for source filenames and sizes, including 3,662 `.changes`
listings; none listed a `.changes` at 64 bytes or less. From classic
packages and the `lib*`, `x*`, and `perl-*` families, 607 permissively
licensed `.changes` files were fetched at pinned source revisions
(357 SLFO and 250 Leap; 600 distinct byte sequences, 15,006,344 bytes
in total). The scan checked UTF-8 decoding, heading and separator
patterns, retained-body candidates, `CETdst`/`CET DST`, signed offsets
and Fedora context. The pinned `changelog2spec` also converted all 607
uncropped files by pathname without warnings. The search was sampled,
not exhaustive; unavailable cases were not synthesized or obtained
by cropping existing entries down to nothing.

### Source pins and crop ranges

| Fixture stem | OBS project / package (revision) | Version | License | Retained source lines (entries) | Boundary |
| --- | --- | --- | --- | --- | --- |
| `slfo--ncurses` | SUSE:SLFO:1.2 / [ncurses](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/ncurses/ncurses.changes?rev=2c2ce9c3dba121f08ee3ed0f85bae169) (`2`) | [6.5.20250531 (`6.5.%{patchlvl}`)](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/ncurses/ncurses.spec?rev=2c2ce9c3dba121f08ee3ed0f85bae169) | `MIT` | 9374–9400 of 9400 (3) | Pre-1997 MET, CET and `MET DST`; 1996 headings clamp to 1997-01-02. |
| `slfo--tcsh` | SUSE:SLFO:1.2 / [tcsh](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/tcsh/tcsh.changes?rev=52532d1d5de9155b52f2fd7687c2ceae) (`1`) | [6.24.15](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/tcsh/tcsh.spec?rev=52532d1d5de9155b52f2fd7687c2ceae) | `BSD-3-Clause` | 1320–1362 of 1362 (8) | MEST, CEST, MET and `MET DST` spellings; date-like body prose; pre-1997 clamp. |
| `slfo--curl` | SUSE:SLFO:1.2 / [curl](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/curl/curl.changes?rev=2b48b64586f06675864a24770cf34c0b) (`9`) | [8.22.0](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/curl/curl.spec?rev=2b48b64586f06675864a24770cf34c0b) | `curl` | 6035–6051 of 7077 (2) | CET first, later UTC near midnight (Nov 20 becomes Nov 21). |
| `slfo--dos2unix` | SUSE:SLFO:1.2 / [dos2unix](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/dos2unix/dos2unix.changes?rev=95c31af45fb69171eefb7aee21a64ad2) (`1`) | [7.5.2](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/dos2unix/dos2unix.spec?rev=95c31af45fb69171eefb7aee21a64ad2) | `BSD-2-Clause` | 177–203 of 454 (2) | CEST first, later UTC near midnight (Apr 22 becomes Apr 23). |
| `slfo--pcre2` | SUSE:SLFO:1.2 / [pcre2](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/pcre2/pcre2.changes?rev=8397cb019fbf53c6c49eb0c60aa0d013) (`5`) | [10.45](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/pcre2/pcre2.spec?rev=8397cb019fbf53c6c49eb0c60aa0d013) | `BSD-3-Clause WITH PCRE2-exception AND BSD-2-Clause AND SUSE-Public-Domain` | 1646–1656 of 1656 (2) | MET first, then MEST during the 23:00 hour. |
| `slfo--python-numpy` | SUSE:SLFO:1.2 / [python-numpy](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/python-numpy/python-numpy.changes?rev=c7344802296c11fe9eb374a3c8cedcee) (`2`) | [2.2.2](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/python-numpy/python-numpy.spec?rev=c7344802296c11fe9eb374a3c8cedcee) | `BSD-3-Clause` | 3526–3571 of 3571 (3) | SUSE heading followed by verbatim imported, star-prefixed date-only RPM headings with e-mail; nested bullets and `#` references. |
| `slfo--unzip` | SUSE:SLFO:1.2 / [unzip](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/unzip/unzip.changes?rev=edc3a0e7889cf3132a6ca83c242e8202) (`1`) | [6.00](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/unzip/unzip.spec?rev=edc3a0e7889cf3132a6ca83c242e8202) | `BSD-3-Clause` | 329–348 of 416 (3) | Date-only heading between timed entries. |
| `slfo--rust1.85` | SUSE:SLFO:1.2 / [rust1.85](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/rust1.85/rust1.85.changes?rev=37f07863f5ee711496b3730d437a12be) (`1`) | [1.85.1 (`%{version_current}`)](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/rust1.85/rust1.85.spec?rev=37f07863f5ee711496b3730d437a12be) | `Apache-2.0 OR MIT` | 1–127 of 127 (complete file) (2) | Complete file with dashed entry separators and equals rules within the entries. |
| `slfo--krb5-mini` | SUSE:SLFO:1.2 / [krb5](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/krb5/krb5-mini.changes?rev=00bc5e5c3c510d3be31d1fe3052266ab) (`5`) | [1.21.3](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/krb5/krb5-mini.spec?rev=00bc5e5c3c510d3be31d1fe3052266ab) | `MIT` | 899–923 of 2337 (1) | Dashed header separator and an embedded equals rule in release notes; star bullets. |
| `slfo--python313` | SUSE:SLFO:1.2 / [python313](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/python313/python313.changes?rev=195c92fa36035349b7f724e4e8889d43) (`7`) | [3.13.16](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/python313/python313.spec?rev=195c92fa36035349b7f724e4e8889d43) | `Python-2.0` | 7158–7168 of 12841 (1) | Doubled `%` inside text, including a continuation line starting `%%files`; UTF-8 punctuation. |
| `slfo--xmlgraphics-batik` | SUSE:SLFO:1.2 / [xmlgraphics-batik](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xmlgraphics-batik/xmlgraphics-batik.changes?rev=d586873dc82cacce786e62bd8756a7c3) (`1`) | [1.18](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xmlgraphics-batik/xmlgraphics-batik.spec?rev=d586873dc82cacce786e62bd8756a7c3) | `Apache-2.0` | 120–149 of 355 (1) | A continuation line starting `%%jpackage_script` and other RPM macros. |
| `slfo--openssh` | SUSE:SLFO:1.2 / [openssh](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/openssh/openssh.changes?rev=bd7ea68f7869c37ecd8c6d3098d1673b) (`8`) | [10.0p2](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/openssh/openssh.spec?rev=bd7ea68f7869c37ecd8c6d3098d1673b) | `BSD-2-Clause AND MIT` | 1118–1128 of 7183 (1) | Indented RPM-style date/address quoted in a body. |
| `slfo--xmlrpc-c` | SUSE:SLFO:1.2 / [xmlrpc-c](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xmlrpc-c/xmlrpc-c.changes?rev=0c29494b6640dd943937945f8bfc749f) (`2`) | [1.54.06](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xmlrpc-c/xmlrpc-c.spec?rev=0c29494b6640dd943937945f8bfc749f) | `BSD-3-Clause AND MIT` | 276–295 of 311 (1) | Unindented RPM-style date lines with no `@` remain inside the body. |
| `slfo--libxml2` | SUSE:SLFO:1.2 / [libxml2](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/libxml2/libxml2.changes?rev=08038ef598f861de465ae2617c568ab3) (`5`) | [2.13.8](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/libxml2/libxml2.spec?rev=08038ef598f861de465ae2617c568ab3) | `MIT` | 2976–2993 of 3358 (1) | An ISO date inside the body is not a heading. |
| `slfo--libwebp` | SUSE:SLFO:1.2 / [libwebp](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/libwebp/libwebp.changes?rev=11b46827ecb64b66723d205c74286dfb) (`1`) | [1.5.0](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/libwebp/libwebp.spec?rev=11b46827ecb64b66723d205c74286dfb) | `BSD-3-Clause` | 85–95 of 476 (1) | A body line starting with `#` and digits; star bullets. |
| `slfo--xfig` | SUSE:SLFO:1.2 / [xfig](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xfig/xfig.changes?rev=802a20a4282316651679572189b15c85) (`2`) | [3.2.9a](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/xfig/xfig.spec?rev=802a20a4282316651679572189b15c85) | `MIT` | 499–568 of 1212 (1) | Fedora attribution in release notes; `%d`/`%f` and star bullets. |
| `leap--SDL3` | openSUSE:Leap:16.0 / [SDL3](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/SDL3/SDL3.changes?rev=36698de455ae22ba7bc3628b91b39be0) (`1`) | [3.2.18](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/SDL3/SDL3.spec?rev=36698de455ae22ba7bc3628b91b39be0) | `Zlib` | 144–158 of 250 (1) | An indented quotation of a complete SUSE heading stays within the body. |
| `leap--bsdiff` | openSUSE:Leap:16.0 / [bsdiff](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/bsdiff/bsdiff.changes?rev=f175d1ec4b2533dc61c288b5c637b0eb) (`1`) | [4.3](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/bsdiff/bsdiff.spec?rev=f175d1ec4b2533dc61c288b5c637b0eb) | `BSD-2-Clause` | 20–28 of 28 (2) | Wrong weekday corrected using the calendar date. |
| `leap--hdf5` | openSUSE:Leap:16.0 / [hdf5](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/hdf5/hdf5.changes?rev=7462d8cf7a9b49ccd5ce53b02fed6472) (`1`) | [1.14.6](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/hdf5/hdf5.spec?rev=7462d8cf7a9b49ccd5ce53b02fed6472) | `BSD-3-Clause` | 194–200 of 1415 (1) | Fedora attribution inside a body paragraph. |
| `leap--libgooglepinyin` | openSUSE:Leap:16.0 / [libgooglepinyin](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libgooglepinyin/libgooglepinyin.changes?rev=faa31dcded104f14a4a95973dd5a2eb1) (`1`) | [0.1.2](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libgooglepinyin/libgooglepinyin.spec?rev=faa31dcded104f14a4a95973dd5a2eb1) | `Apache-2.0` | 13–32 of 32 (4) | CST then UTC, a wrong weekday, and a Fedora reference in the body. |
| `leap--libpng12` | openSUSE:Leap:16.0 / [libpng12](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libpng12/libpng12.changes?rev=c9294fcdc3da31b1e3df87a36e170260) (`1`) | [1.2.59 (`%{major}.%{minor}.%{micro}`)](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libpng12/libpng12.spec?rev=c9294fcdc3da31b1e3df87a36e170260) | `Zlib` | 642–678 of 678 (7) | CET first, then CEST, MEST and MET in an unbroken historical tail. |
| `leap--libserf` | openSUSE:Leap:16.0 / [libserf](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libserf/libserf.changes?rev=0e0130150b0d1532400a1e29c2806720) (`1`) | [1.3.10](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/libserf/libserf.spec?rev=0e0130150b0d1532400a1e29c2806720) | `Apache-2.0` | 411–431 of 431 (2) | Indented, quoted star-prefixed RPM dates with addresses stay in the body. |
| `leap--xorg-x11` | openSUSE:Leap:16.0 / [xorg-x11](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xorg-x11/xorg-x11.changes?rev=df82d9f5027b1c57ab8900111d8746c5) (`1`) | [7.6_1](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xorg-x11/xorg-x11.spec?rev=df82d9f5027b1c57ab8900111d8746c5) | `MIT` | 499–533 of 2799 (2) | CET first, later UTC near midnight (Nov 1 becomes Nov 2). |
| `leap--zlib-ng` | openSUSE:Leap:16.0 / [zlib-ng](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/zlib-ng/zlib-ng.changes?rev=7a752ad25dc6ad0ff8125bce8197afb8) (`1`) | [2.2.4](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/zlib-ng/zlib-ng.spec?rev=7a752ad25dc6ad0ff8125bce8197afb8) | `Zlib` | 85–121 of 351 (1) | Body lines starting with `#` and digits, plus nested star bullets. |
| `leap--liboauth` | openSUSE:Leap:16.0 / [liboauth](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/liboauth/liboauth.changes?rev=8ab566d2ba3b22339a939be2b9751492) (`1`) | [1.0.3](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/liboauth/liboauth.spec?rev=8ab566d2ba3b22339a939be2b9751492) | `MIT` | 7–17 of 71 (2) | Single `%` on a continuation line, exercising escaping outside the first body line. |
| `leap--llvm` | openSUSE:Leap:16.0 / [llvm](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/llvm/llvm.changes?rev=765f3a48dd52a2a75dea383b685f332b) (`1`) | [21 (`%{_sonum}`)](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/llvm/llvm.spec?rev=765f3a48dd52a2a75dea383b685f332b) | `Apache-2.0 WITH LLVM-exception OR NCSA` | 1321–1331 of 1782 (2) | Wrong weekday in a later UTC heading. |
| `leap--xlockmore` | openSUSE:Leap:16.0 / [xlockmore](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xlockmore/xlockmore.changes?rev=7abb8ed1053ae4ad8ca8727a36046de0) (`1`) | [5.80](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xlockmore/xlockmore.spec?rev=7abb8ed1053ae4ad8ca8727a36046de0) | `MIT` | 964–989 of 989 (4) | 1997 and 1996 CET and `MET DST` headings; pre-1997 clamp and body without a leading dash. |
| `leap--xar` | openSUSE:Leap:16.0 / [xar](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xar/xar.changes?rev=08537a3c4d8efaa3d3141edab00ff6c7) (`2`) | [1.8.0.0.503 (`1.8.0.0.%{apple}`)](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xar/xar.spec?rev=08537a3c4d8efaa3d3141edab00ff6c7) | `BSD-3-Clause` | 168–175 of 175 (3) | Adjacent star-prefixed date-only headings with no dashed separators. |
| `leap--xterm-console` | openSUSE:Leap:16.0 / [xterm-console](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xterm-console/xterm-console.changes?rev=e948cb3acdb0075d2793e676e4727864) (`2`) | [1.1785509059.165d3b6](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xterm-console/xterm-console.spec?rev=e948cb3acdb0075d2793e676e4727864) | `MIT` | 82–90 of 90 (2) | Date-only star-prefixed heading follows a timed UTC heading. |
| `leap--xdotool` | openSUSE:Leap:16.0 / [xdotool](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xdotool/xdotool.changes?rev=3f7c4eb2b89214ecb0293b959f426a77) (`1`) | [3.20211022.1](https://api.opensuse.org/public/source/openSUSE:Leap:16.0/xdotool/xdotool.spec?rev=3f7c4eb2b89214ecb0293b959f426a77) | `BSD-3-Clause` | 102–146 of 166 (3) | GMT followed by BST and UTC. |

| Fixture stem | Whole source SHA-256 | Retained `.changes` SHA-256 | `.expected` SHA-256 |
| --- | --- | --- | --- |
| `slfo--ncurses` | `30937dc9796a07ba9d72032a4583e3fe4764b69e9f76fc685ffe1fa4dc2c554f` | `0642eabcad600a805cc11d4c14a9874d12576208c3aa2dda7f5564a99774cbd0` | `783baa4f329dbf13cde771da83fffe4ab3f9d74e0b4879afc17ab59da94bd565` |
| `slfo--tcsh` | `b928fe45f9ba8341b7313235e71f37e27a98f6bf7f1ae82cf6d1b995ec4df008` | `fed20e9cb35a11934b838642fd2aba840b9fa9527e49a99ad70c9dd34247b387` | `e2e93a0d1d3f842895d0fa251afc2c6b574392826edbd29fddc8c2ed7c61b52c` |
| `slfo--curl` | `ec9c0f133d5fd6adbd8a7b73ae6abd994661fd1c65de1d75bd1e9c3d536ef323` | `e82004cf52c83e8cd776c11531c993d5f8105d8c536ad6f94fff1521966f3052` | `04a6e787ec2598edf8ad59c1448dd3ad0209c9e3590273268f0aca22c718e986` |
| `slfo--dos2unix` | `37f81a2a067507b57fbe0620d53be6d1ab55c843111d85325f67ebcb6ba74c99` | `f5f6b693a495783103e8f93405ad8ebb634f9eca30cc3b5cb32f237cf8cc7138` | `17df829e922221d0c4bb514e1760c3f92b838333756797060cfe902d66f532f9` |
| `slfo--pcre2` | `99d779fd15e837f6295be45fc80eb6e9aa0e7b34be0301ebe9430fa3ff290e51` | `e3f69d74a7e14569059606e59ca6310362a248ae98bf65809ca42dde1d20ea08` | `1817744408e2067948505a0f1da02321f7d4b26cef4e9107bed9b247608d4927` |
| `slfo--python-numpy` | `e11638b94dff154b950d8305b5d0a9c66481456963d8bff916ec6ffca667aacd` | `adf325f3b5ecd39df498b9b97b662bc46eadeef0b47eda40d9ef6fdce2622920` | `87b669be844229742829d2eb00f76eca258a41117e0de7276bfd58fcf0f7c9dd` |
| `slfo--unzip` | `5898379f67bb70b155a006ca02ec7e0a14744f770727aaae93ec0592c57a7d0e` | `1d2b668adc3ddd7dcd301516b056e5ef45fd7ad33374d9d20ded0f588e310ef9` | `5dedc2ba5ae6b65952bc8aaf9c1c1733490b80b0b68d3b76519f134e25b3f363` |
| `slfo--rust1.85` | `33fa34fd3cafedb1e2396e4e230951e50fc5a7304c0044b5444626e0daaab74b` | `33fa34fd3cafedb1e2396e4e230951e50fc5a7304c0044b5444626e0daaab74b` | `43e970bbff2412440426c9e9c162f80cf02316944166debbf7bd53e84a8336b0` |
| `slfo--krb5-mini` | `f839947cb97156de2c6e8f2bf9eb9039bd5d93a033688b8df4806afd8dacfaeb` | `387256bb65c868958d075dd00aa2dba06bb92e07b0614d91695aab955f7a1557` | `3bde59d01818076fd6bce0bdf35b2b172e6b427d8ac5869558181272b04d25ba` |
| `slfo--python313` | `dbd90e6f63c5961d60704c2c00ce3ef276938ebe41d83ea2e1e1546d9b7f1982` | `2b1a46b5dcfd66191655c731eded5300072547017c72c9953f3cec871f550548` | `463e3b2e73467b6211266de2559509eb865c52c7318b56e63964f78686d6f773` |
| `slfo--xmlgraphics-batik` | `86febf9d15135fcdb209c51c4a8b0aaacdc754184c7367fdbcd5d62fa2b2b79c` | `f6199c9ab4a8af67db0f4d6c571cacadaa0ca094315d4c49892a5685da496f6e` | `176e556528afd431780d45557bb0c88537319503291d14f4beaac7d0e4cf9137` |
| `slfo--openssh` | `db3be97e7c3484a3167e351e3282e3820552d0db709cb9b01960fa66238a3db7` | `3beda7ae60c5c07634ef7a9dae383de825f2b0f6516f62fb34765b574cb0b145` | `316d8886a36ecae3240a0f094a78d0d3698ba539aae16a615697b31927a114c2` |
| `slfo--xmlrpc-c` | `1426b7886f7c6b9ef7f6ea05686110f28e839d4d4efe29cc5dbc24f7bbfa76a1` | `544f9440e8d10736d572575d5b7772a90c6a74eba0b97c266a20ae86806e6be7` | `83b1ad9b096ecb30002204f6e9eee9b492a2d8c3671949a5f18c308e6b1775da` |
| `slfo--libxml2` | `582bcd052a3ff1d209bd0aebff7e3ba14c04f7dfa11867c690d355d11ecc384c` | `7b7cbb8be7ff1b2eb93071bb15fb8db7b5750af23fc7206bfe7e15a1f19fa976` | `4f87dbeb5296973a9576d37b0e07c48092a5617609f8f6c469c19fc057f640de` |
| `slfo--libwebp` | `9228b6e6468a08dd1dc25dcd1ec4b67baa2c01f54a7ee2d18baf378d07d97591` | `afb67b4ff522256a69435a81996a4fc15feb28661b5be6d3b23b0e711cab9a3d` | `b0ae807ce670906bc78a8e4ae89ccacc92b599d6722f263b1f3f75570451b057` |
| `slfo--xfig` | `12dbf5363f3bc70bd0e1282df90bd8d939803ba595036ec1713155abfd402e54` | `5c33b9e089ad49d96222a2821f529f486d70f5c6b9a47f351bd0978da1bdf0c8` | `efafbc53b43ad5769992062d281aa8e4a383964593f402b1b693407663d0036e` |
| `leap--SDL3` | `470b5031b6f92c68e3c44c79656ff043ecfb8ed497e0064c6230bbf8790e48f8` | `b07e2a2dad69073a6d8a922932a6e45ccba450e9d7667f2817a58f0a36e8d12d` | `a09f00632d5bb89ffc27482a5de2a145d36dccdcdced5ee0b24c9ce87e6cd8c9` |
| `leap--bsdiff` | `a4fb5679a726a91567d403c9ef88f26ba6b918c4a1f8f9cdd319485283dcb337` | `c2f7dd26d012906011534802ec0fa9d1cba772300a18c3cf7d7d3fa80e4e88ae` | `faa0eb2cb2a35ba89f8e06072c92345cb4194a92133794c520aa826d9bf0be27` |
| `leap--hdf5` | `357c507a0d892cab171434f9904563185edb943e04dab6ed7c242e1a0ec91dec` | `a7a3b6b72feec81c0c643ec3f71ff1ae0d125388bf431e870ad5cbaed3614403` | `80e7604513c5c9d90fb50a37f52f0e6504f24ddf2962a677307ac0ddfe17238c` |
| `leap--libgooglepinyin` | `f27b99e2dcbec1d73749949c0a04964dbec1c26c34d9aa32e624573ef9c7232e` | `86e1f546eef58977b642221f459b13bf36131992be039aaa8e7324dc93d90c85` | `724a00adac05a61dbf91d11de78e9ea7289a09f76119ae637e440aba766b1e4c` |
| `leap--libpng12` | `fea3d0784c776d1d27e6883385a0200b0b0b3c1efc264d0c00e4241895d9e59f` | `f5ff48bb4b09796d9000bfeca4a41381827d1b9509ff7176f9deafb1a3f9a24e` | `7c5618c2cd8b0fac7393c29fc08f3aedeee110ed6f089f176ad75383e5fc1ebd` |
| `leap--libserf` | `ed1015d5eb387c9cc2f775a39018decbd02ee4621356b8bd056a39b5f8c298fb` | `254f0410b08e234abf59a616b8ab440597c8ddd668bca250b9c31600020256ae` | `a0d1aec7175f6e94c284a6a89c08684c5a59cf5b7965811e75d0a96611a01941` |
| `leap--xorg-x11` | `fb44b7880d12b46c31a3a17c18f099605acf535b16376a95b06ab38482f9b062` | `7f98a2a7e290246593b754d9514b155e4c73710035c0808a618f2e4454380d28` | `243a33714cda8824888d51cd75d593ad8ebbe5e53b3f6af14db8747748be2bff` |
| `leap--zlib-ng` | `1fe9a39a011a4cd45e3cb8b234d5dd02cc0646fe0a39fa08b73f8f348301b154` | `6d7eab629309fcd977ce104e2bcd724ebc382b5539746903ce9c2780a0e7006c` | `66116c61260fba1aa7249434e7eddcecdccc5d0ed400c9f0b3c98b5d09948038` |
| `leap--liboauth` | `67d371bea32e0ddc2c976f4f6f10fd235e9975314a1f6c99e382b5d66afff603` | `320701c9a7cd5de7fbf667002ee25b4125a390e386a7147ae613e0574d1e7713` | `7925e9f84d2dc4ea64f1a00299fc77eb413dca70fb2a8234c9ad508e74c2769f` |
| `leap--llvm` | `f431ce451240ce1f27b08664a7236d163cbff6efcb7bb737afe782d107053a85` | `715c7127047f782c7cb55d02cc7a604bb8659d8fba9b66ccd78ea8daff837674` | `14d3aafe18028da40570a81bbcf1f87a9f359fce56f4417dfc4dae326dd2a641` |
| `leap--xlockmore` | `42444ab8aab36847bf4cb0f29bf236f7c93332cc6662f6a8032646f6b7f2df27` | `817845d32e89cf94d92dfc3eccaeca2f8e725832ef745c98063df19a34406de2` | `d1ade904fd0f454e9707170c36e9644e52527a637ef3beee2c3c1cb4d4d6edc6` |
| `leap--xar` | `d399e5e7fcd4f7412c4f8f4769bc94a535fdc0a658df09e4ec3f08398e584a66` | `02c8171d7d2a10f2ea6242570f5c2a5726e26aee87318b13903eba294c1ce2fc` | `6324555e352707e888cdbfed68fed4c1f31176f5d765ae38b415825ba1cbaa66` |
| `leap--xterm-console` | `c41104b74919c9e2acaf82101af0905a4446db69ee0ab090a760d1af9a8bdde4` | `9b3520d3b455598c21c5cebc4e112850b5f9f526edbdc5cc3c3d99da240bef5c` | `d48f8366fa4ef58b9dc40ab19b8d3ebebf6727e1264aee1b18f5d4da973a1fc0` |
| `leap--xdotool` | `237a87be2b37b40621c1d0a5b807e9b175eea257a3dc832d4b7ebb55f57e96a4` | `c9a31016084b2e4ee73210068e9a538ba3e66430790514a1a565f4546f16d1ae` | `a8c9811477faeadaedd12e0fb11987b32f713f8e0211fff4852e02c9cdf8f3e6` |

## Changelog selection (`select/`)

Each `.txt` is one real recipe filename followed by the complete original filename inventory. OBS order is the order of `<entry>` records in the immutable `?expand=1&rev=<srcmd5>` response; openEuler order is from `git ls-tree -r --name-only <commit>`. No names were invented, dropped or rewritten. The leading space in ` wdisplays.changes` is intentional. A `.expected` file is precisely the selected original filename followed by LF, or zero bytes if no `.changes` candidate exists. No source file bodies are redistributed by these fixtures. Versions, release fields, and license expressions below are the literal values declared by the selected spec, not SPDX normalization.

### Oracle

[`openSUSE/obs-build` 20261204](https://github.com/openSUSE/obs-build/tree/a1d70618b41ab5bc2f31985ae20d9af106060745), commit `a1d70618b41ab5bc2f31985ae20d9af106060745`, verified by resolving both the Git checkout's `HEAD` and `refs/tags/20261204^{commit}`. [`changelog2spec`](https://github.com/openSUSE/obs-build/blob/a1d70618b41ab5bc2f31985ae20d9af106060745/changelog2spec) SHA-256 `9be6ab73cb5ef8d4933a6be6d22214a23b4d785962fba89d51233680241bdace`. For each fixture, invoke:

```sh
env -i PATH="$PATH" LC_ALL=C TZ=UTC PERL_HASH_SEED=0 PERL_PERTURB_KEYS=0 \
  perl "$OBS_BUILD_CHECKOUT/changelog2spec" --selftest "${recipe%.spec}" "${candidates[@]}"
```

`candidates` consists of the original inventory entries ending in `.changes`; this and stripping `.spec` reproduce the production `--file` adapter. `--selftest` calls the same `map_changes` selector and prints no LF; append LF only for nonempty stdout. A no-candidate call emits an uninitialized `print` warning to stderr because the selector returns `undef`. Recipe and selected file downloads were checked against the MD5s from the pinned OBS inventories. The SHA-256s below cover the exact downloaded inventory XML or generated Git tree listing, original recipe bytes, fixture bytes, oracle golden bytes, and selected changelog bytes.

### openEuler 24.03 LTS search

- Queried the official [release source repomd](https://repo.openeuler.org/openEuler-24.03-LTS/source/repodata/repomd.xml) (SHA-256 `32d0a402c238ff51eae3dd872b16266a0f237928b11cb8d0e96fe06df6aeeb0e`, repository revision `1716989981`) and its [source RPM filelists](https://repo.openeuler.org/openEuler-24.03-LTS/source/repodata/588d58ce8fae0dec61673d28f8d8e92f4425c63f0d6973fcc9681d685db3d950-filelists.xml.zst) (compressed SHA-256 `588d58ce8fae0dec61673d28f8d8e92f4425c63f0d6973fcc9681d685db3d950`, decompressed `e496057095f723d5a5cbc2e35b624167302a668bedddde0a370b980b3760cd08`). Searched all XML `<file>` paths ending in `.changes`: exactly one match in 4,881 source RPM records / 29,075 paths, `kmod.changes` in `kmod-30-4.oe2403.src.rpm`.
- Checked out the `openEuler-24.03-LTS` branch of `src-openeuler/{bash,coreutils,curl,grep,gzip,kmod,patch,tar,xz,zlib}`. Searched complete tracked paths with `git ls-tree -r --name-only HEAD`; none of those branch tips contained a `.changes` path. Verified inline `%changelog` entries from the pinned `zlib` and `xz` specs. These results do not claim to cover every release branch tip outside the sample, or arbitrary later updates not in the official release filelists.
- For the release repository's `kmod` hit, unshallowed the release-branch checkout and ran `git log --format='%H %s' -- kmod.changes`. The [historical fixture commit](https://gitee.com/src-openeuler/kmod/tree/31304415314494864b87d932646a2095eaec2da8) is on the release branch, at spec version/release `30-7`, not the published original `30-4.oe2403` package. Its spec explicitly `%include`s the separate changelog, which already uses native RPM `%changelog`/`*` headings, not OBS separators. [Commit `c42c91e12bd28fc8f4ec15e4cfc91655bbde3191`](https://gitee.com/src-openeuler/kmod/commit/c42c91e12bd28fc8f4ec15e4cfc91655bbde3191) moved it inline; the sampled [branch tip `da7eab0bb44723bd93fe22a768a2bc43f49b5096`](https://gitee.com/src-openeuler/kmod/tree/da7eab0bb44723bd93fe22a768a2bc43f49b5096) no longer has the file.

### Coverage and limits

15 cases total: 12 pinned OBS inventory cases (11 distinct OBS packages) and three pinned openEuler cases. OBS includes competing service aliases and original service prefixes on recipe and changelog filenames, exact candidates defeating shorter unrelated candidates in `_multibuild` inventories, actual two-hyphen variant recipe names, and a no-match singleton fallback. Two cases contain genuine non-exact substring relationships: ` wdisplays.changes` is returned for `wdisplays.spec` but is the sole candidate; `python-rpm.changes` competes as a substring match for `rpm.spec` but loses to shorter `rpm.changes`. These do not independently prove that a longer non-exact candidate beats a shorter unrelated file. No real pinned inventory was found where a literal `-flavor` or repeated hyphen-plus-dot trimming alters the result, or where shortest fallback resolves a choice among distinct normalized names. The `openQA` and `qemu` examples have singleton changelogs, so upstream does not need to run its trimming loop for them. Do not treat these cases as proof of the missing branches or substitute fabricated names for them.

### Fixture provenance

- `ishiiruka-dolphin-service` — OBS `Emulators/ishiiruka-dolphin`, revision `12`, srcmd5 `72ab6de7f57fcf6bb265b99e23233080`; spec `Version: 5.0.20220626+git.cba6d727`, `Release: 0`, `License: GPL-2.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/Emulators/ishiiruka-dolphin?expand=1&rev=72ab6de7f57fcf6bb265b99e23233080); [recipe](https://api.opensuse.org/public/source/Emulators/ishiiruka-dolphin/_service:set_version:ishiiruka-dolphin.spec?rev=72ab6de7f57fcf6bb265b99e23233080).
  - Generated recipe name with `_service:set_version:`; singleton changelog. Selection: `ishiiruka-dolphin.changes`.
  - SHA-256: inventory `ceeb019ae7cc6e33df4ae6444d8c44aca9ac8cf668d5887147ee49d9d1535bf8`; recipe `352d09529b45604d8287ac9e76b82cfc0b9cf9f0bdcb2a202584170d02501542`; fixture `a82aa0354b54a97fcc5832c5451eabc427db2ab4e7039693b0cecdfe1573217d`; oracle output `75ca42d0ccf41690aaaef0e32c6f9d6d05677f15b4a0db26349ee3cb465fe532`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/Emulators/ishiiruka-dolphin/ishiiruka-dolphin.changes?rev=72ab6de7f57fcf6bb265b99e23233080) SHA-256: `3ba342da5c61a77dcfe173c89235da886134c39af40f974ce58fb92924b70021`.

- `tartube-service` — OBS `home:Herbster0815/tartube`, revision `749`, srcmd5 `3ca5d84a8ca77ed2fb8260e66f90be99`; spec `Version: 2.5.x+git.20260921T142946~823e873`, `Release: 0`, `License: GPL-3.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/home:Herbster0815/tartube?expand=1&rev=3ca5d84a8ca77ed2fb8260e66f90be99); [recipe](https://api.opensuse.org/public/source/home:Herbster0815/tartube/_service:set_version:tartube.spec?rev=3ca5d84a8ca77ed2fb8260e66f90be99).
  - Generated recipe and competing raw/generated changelog aliases; selector returns the raw generated filename. Selection: `_service:tar_scm:tartube.changes`.
  - SHA-256: inventory `11c7940a8df8985a95833c7dcf824b739228894ec1e437c390d88f92dc5600af`; recipe `b8c37daac9f08a1ac883d23d77c89f2029f64da3cfee9921896a60776b218485`; fixture `2a279f831ab35261e97dca00debe2652e27e702d3dd597f10b0a73e5b97d9b66`; oracle output `dc459e3923b134c8fba06fcf8ace83eeb5159afc46c94a94ae8e9dffc410d9a6`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/home:Herbster0815/tartube/_service:tar_scm:tartube.changes?rev=3ca5d84a8ca77ed2fb8260e66f90be99) SHA-256: `19c25049fa904f454a8bbf35e6c3f60902a297f2940bc8c5eb3b272703dbfbaf`.

- `tn3270-service` — OBS `home:PerryWerneck:pw3270/python-tn3270`, revision `27`, srcmd5 `338e6dce41e6ba2ccf7591046c86074c`; spec `Version: 5.5.1+git20261030`, `Release: 0`, `License: GPL-2.0`.
  - [Pinned inventory](https://api.opensuse.org/public/source/home:PerryWerneck:pw3270/python-tn3270?expand=1&rev=338e6dce41e6ba2ccf7591046c86074c); [recipe](https://api.opensuse.org/public/source/home:PerryWerneck:pw3270/python-tn3270/_service:set_version:python-tn3270.spec?rev=338e6dce41e6ba2ccf7591046c86074c).
  - Generated recipe and competing raw/generated changelog aliases; ignores the real Debian recipe and changelog files. Selection: `_service:tar_scm:python-tn3270.changes`.
  - SHA-256: inventory `76df5e9b53f5ebaf6e48d92c63219e1671a5ff03bcda849b72b9eb1b3a4ede39`; recipe `f1202162568e240dbb492d6c3d5860964dae8b4c34cc4e281f4db7768f7d2016`; fixture `1bfda0850db9ede91a5e6fdc5a19126ddae0cfc781cd0cb98bc945b96579afe2`; oracle output `4c3fe07a7c3a6349905c19c8db168d695321b8b003a6d46c9fbc419b8e03ceac`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/home:PerryWerneck:pw3270/python-tn3270/_service:tar_scm:python-tn3270.changes?rev=338e6dce41e6ba2ccf7591046c86074c) SHA-256: `3dc37197a3282834445ce1b045a0ad4c945132871ee4bc8ecc717c2d78c49f06`.

- `swaylock-effects-service` — OBS `home:mantarimay:sway/swaylock-effects`, revision `8bc5103ddd7a4c188d871c32fbd3b643`, srcmd5 `8bc5103ddd7a4c188d871c32fbd3b643`; spec `Version: v1.7.2`, `Release: 0`, `License: MIT`.
  - [Pinned inventory](https://api.opensuse.org/public/source/home:mantarimay:sway/swaylock-effects?expand=1&rev=8bc5103ddd7a4c188d871c32fbd3b643); [recipe](https://api.opensuse.org/public/source/home:mantarimay:sway/swaylock-effects/swaylock.spec?rev=8bc5103ddd7a4c188d871c32fbd3b643).
  - Generated `_service:obs_scm:` and unprefixed changelog aliases; recipe is unprefixed. Selection: `_service:obs_scm:swaylock.changes`.
  - SHA-256: inventory `be2e7affad903c12048a5d5a08e9d5d62c731fead0920f3fbf20ebabb22675cf`; recipe `14e23f1bcee167226aa86f3af04630529ea21a7897a121011c16835d5efd03c1`; fixture `00c359b4fb6c2d64c9bd7f9fb65c701228e6dfa7e7d368ae54020199950d3b91`; oracle output `f551581759f65676171a3496d1f2dae508238a338c29515b1a8e14d023629a4b`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/home:mantarimay:sway/swaylock-effects/_service:obs_scm:swaylock.changes?rev=8bc5103ddd7a4c188d871c32fbd3b643) SHA-256: `e60e0e1bf6bbac5cb347eff89f110b05b5d2c66ba5a587f85246c189fc435046`.

- `freetype2-ft2demos` — OBS `openSUSE:Factory/freetype2`, revision `116`, srcmd5 `eeb4dd4d1df26bab0890f530e6f9fa2f`; spec `Version: 2.15.0`, `Release: 0`, `License: GPL-2.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/freetype2?expand=1&rev=eeb4dd4d1df26bab0890f530e6f9fa2f); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/freetype2/ft2demos.spec?rev=eeb4dd4d1df26bab0890f530e6f9fa2f).
  - Additional real `_multibuild` recipe; its exact match beats a shorter different changelog. Selection: `ft2demos.changes`.
  - SHA-256: inventory `a68907ecfcccde70e057b42ccc07b7d45446e9f3fc32f78d0749958b94a9df80`; recipe `6dadea1a606d2def5a80d791ae384cad112e15567a812734dfa0774876bab4cd`; fixture `b8552b959364c5b38238d5a653f3f8b611bebf888c14b02dd3467e6eb0f49668`; oracle output `c2a20e162e04accdc3ac0965e351705ab45c484201ee304dc71e855705bd8d56`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/freetype2/ft2demos.changes?rev=eeb4dd4d1df26bab0890f530e6f9fa2f) SHA-256: `28ef64fa16c6e62414ca596bce699be62bf1b721dedddfc8373de2f1fb2edeb1`.

- `rpm-python` — OBS `openSUSE:Factory/rpm`, revision `331`, srcmd5 `2ee3f3354969d92047a81ee8f810dc80`; spec `Version: 4.20.1`, `Release: 0`, `License: GPL-2.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/rpm?expand=1&rev=2ee3f3354969d92047a81ee8f810dc80); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/rpm/python-rpm.spec?rev=2ee3f3354969d92047a81ee8f810dc80).
  - Additional real `_multibuild` recipe; its exact match beats the much shorter `rpm.changes`. Selection: `python-rpm.changes`.
  - SHA-256: inventory `437521bdd2a9df651fbcc2179b73ac2aa7e4dc3937def9abddbd79911850ba36`; recipe `3a01b7522c50e3a0008bdf8b126d0705d1e6d5b9c8b93f5ba8e2a3642e8f7a39`; fixture `13f44ab04c670223185161c9a88aa3c9ea96f604e4ccf0bc4eec29c202e29470`; oracle output `6eaade01c2db3bd5b85a4a1f858b22ef14a966d0921cf9148b8f2f88c7fefcda`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/rpm/python-rpm.changes?rev=2ee3f3354969d92047a81ee8f810dc80) SHA-256: `c1565b12b7c8676780eb0904c92fa42b25f7bee7e7cb77d0b5dfdc6e60a37182`.

- `kernel-obs-build` — OBS `openSUSE:Factory/kernel-source`, revision `878`, srcmd5 `f16588590e7818cf9d8a7de5d8dd73a5`; spec `Version: 7.4.0`, `Release: <RELEASE>.g1afd16c`, `License: GPL-2.0-only`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/kernel-source?expand=1&rev=f16588590e7818cf9d8a7de5d8dd73a5); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/kernel-source/kernel-obs-build.spec?rev=f16588590e7818cf9d8a7de5d8dd73a5).
  - Additional real `_multibuild` recipe among many similar candidates. Selection: `kernel-obs-build.changes`.
  - SHA-256: inventory `6696265b668f31f5c00dc0d928bd17571cc8a27c7407bba0d589082aa8f517a0`; recipe `db91d5ca931665aa1b580898046c532a4febb5b90e7e70ef41b14b0cb62fe2f2`; fixture `cb1f722147457b778cff20763ce36f9a47f87521a0cf7138dd99be60cece4ce1`; oracle output `8230baa2fc6a5c7e3c0408840b8dc0f644f71f5d9db22cf0f50b0e212f89d89a`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/kernel-source/kernel-obs-build.changes?rev=f16588590e7818cf9d8a7de5d8dd73a5) SHA-256: `c87066d3cb97cf38b8998514fdd670c8766c174beb6f2b6971a791caf0c328ab`.

- `openqa-client-test` — OBS `openSUSE:Factory/openQA`, revision `928`, srcmd5 `b790292a12a1ad4dd453ee05804ce9aa`; spec `Version: 5.1798531922.d73882d4`, `Release: 0`, `License: GPL-2.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/openQA?expand=1&rev=b790292a12a1ad4dd453ee05804ce9aa); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/openQA/openQA-client-test.spec?rev=b790292a12a1ad4dd453ee05804ce9aa).
  - Actual recipe with two hyphen suffixes sharing the sole `openQA.changes`; not branch-discriminating trimming coverage. Selection: `openQA.changes`.
  - SHA-256: inventory `564fb01ede0fb58b71a7fe8464c6d659664b630346efbfa6c8be99c88aef2ea8`; recipe `33c10337c6fe1042779aa4287eb2db82a56466b1ee146df23e33b15a4b1aaaf6`; fixture `9f65df85582120a8cedb101f5c5085d3881376eea05e1fa21228c45b8a36a4d3`; oracle output `7e84366742b7fb04a2d5090a92556de2a2aff1e46b1d25ee62ca9098b6197659`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/openQA/openQA.changes?rev=b790292a12a1ad4dd453ee05804ce9aa) SHA-256: `3be8827ec325492fe478daebd573e33861b1ea28df34c851516aadcea3229d23`.

- `gcc16-cross-riscv64-elf-bootstrap` — OBS `openSUSE:Factory/gcc16`, revision `13`, srcmd5 `0275e4199ff0d5f2dca44c9bd0acb10b`; spec `Version: 16.2.1+git9901`, `Release: 0`, `License: GPL-3.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/gcc16?expand=1&rev=0275e4199ff0d5f2dca44c9bd0acb10b); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/gcc16/cross-riscv64-elf-gcc16-bootstrap.spec?rev=0275e4199ff0d5f2dca44c9bd0acb10b).
  - Unmatched `_multibuild` recipe, many non-changelog siblings; only `gcc16.changes` exists, so fallback has no competing length. Selection: `gcc16.changes`.
  - SHA-256: inventory `4252398220deb1bd19ce561eb31efabe7e597e6293bf71e2bdab19ae5f648d84`; recipe `4588482d8c0e9854330c4d81b07a4fbffbec95d2b8ef1b145b377e0bf0837795`; fixture `c0d195d40dbf898a45f510762c8f5cd2df85f136cb8d7750566d4b65c91103ba`; oracle output `c35489b8759656177a4c5f579f285febeb173492e499d14eff4f9f0506336ffb`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/gcc16/gcc16.changes?rev=0275e4199ff0d5f2dca44c9bd0acb10b) SHA-256: `c9f8e7d537208d2973aee237c4e7b97133f407a4cd3fbd67865da2592f7a0dc2`.

- `qemu-linux-user` — OBS `openSUSE:Factory/qemu`, revision `315`, srcmd5 `145519b1b9cbbe7cbbf49a279efb5e60`; spec `Version: 11.1.3`, `Release: 0`, `License: BSD-2-Clause AND BSD-3-Clause AND GPL-2.0-only AND GPL-2.0-or-later AND LGPL-2.1-or-later AND MIT`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/qemu?expand=1&rev=145519b1b9cbbe7cbbf49a279efb5e60); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/qemu/qemu-linux-user.spec?rev=145519b1b9cbbe7cbbf49a279efb5e60).
  - Actual recipe with two hyphen suffixes sharing the sole `qemu.changes`; not branch-discriminating trimming coverage. Selection: `qemu.changes`.
  - SHA-256: inventory `1dd008f5291d936554fed1cdb6bdc98412d469447c05542dec8da1f9d5511f89`; recipe `79b7ac848c0adc48b850882262438508eef1a5cfa24dd84bcc50695275a77473`; fixture `efe4a6cc4a2a8a1f3e575927a8fb27864d1a2e3eca11ba678643f6bdf57f141e`; oracle output `d8c07473c0a160b24965d25a4f0bd67f1bd3be05f962f96644fc33176bddbcd6`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/qemu/qemu.changes?rev=145519b1b9cbbe7cbbf49a279efb5e60) SHA-256: `79a7d98c4eb7268501f2cb48a0a96c342c33eece4969741f9991f2e8339e8e9b`.

- `openeuler-zlib-inline` — openEuler `src-openeuler/zlib`, `openEuler-24.03-LTS`, commit `84b6d11e59443d9ca38e7791f9fcdffb7cafc535`; spec `Version: 1.2.13`, `Release: 4`, `License: zlib and Boost`.
  - [Pinned inventory](https://gitee.com/src-openeuler/zlib/tree/84b6d11e59443d9ca38e7791f9fcdffb7cafc535); [recipe](https://gitee.com/src-openeuler/zlib/blob/84b6d11e59443d9ca38e7791f9fcdffb7cafc535/zlib.spec).
  - No separate changelog; changelog entries are present inside the spec. Selection: `None`.
  - SHA-256: inventory `b4b9844bc3cf72c94bed9c76a0ab2ffe527e53580128bf5211dd6e77d3ef2e85`; recipe `c89a068a7b70f5469833e11779e8dae9b4dede450f51313b7a45fb7534248ac2`; fixture `fb728eb2e67b69900b27d453c4010f698db3d23e0b345ef498211181b41e08f6`; oracle output `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`.

- `openeuler-xz-inline` — openEuler `src-openeuler/xz`, `openEuler-24.03-LTS`, commit `ac8412a2d302de195190dbd16fe3280a6cd2ba94`; spec `Version: 5.4.7`, `Release: 6`, `License: GPL-3.0-only`.
  - [Pinned inventory](https://gitee.com/src-openeuler/xz/tree/ac8412a2d302de195190dbd16fe3280a6cd2ba94); [recipe](https://gitee.com/src-openeuler/xz/blob/ac8412a2d302de195190dbd16fe3280a6cd2ba94/xz.spec).
  - No separate changelog; changelog entries are present inside the spec. Selection: `None`.
  - SHA-256: inventory `f6b0a078bc1bb862856882d1d77571ac45fd2b3badb32d11bbccd2e833f8bc6f`; recipe `c6e52482e2131baeb2dd1198a5b3d81182050d46c94dd216a92e4bdc5e686317`; fixture `400e278f87e3e5d05e4dafdc6cbc9ca2e352cddcbf1fd2b333f0a0abf5d3c0ea`; oracle output `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`.

- `openeuler-kmod-separate` — openEuler `src-openeuler/kmod`, `openEuler-24.03-LTS`, commit `31304415314494864b87d932646a2095eaec2da8`; spec `Version: 30`, `Release: 7`, `License: GPLv2+ and LGPLv2+`.
  - [Pinned inventory](https://gitee.com/src-openeuler/kmod/tree/31304415314494864b87d932646a2095eaec2da8); [recipe](https://gitee.com/src-openeuler/kmod/blob/31304415314494864b87d932646a2095eaec2da8/kmod.spec).
  - Historical release-branch source has `kmod.changes` in already RPM-formatted `%changelog` syntax. Selection: `kmod.changes`.
  - SHA-256: inventory `530cf79dc405f279a7a2849ad18619556157256de4ccf295f68a0eabf584e5fb`; recipe `dc7437e83c54e152cc7e8d3d886b465eacaf88c8d8ca174127e768f7e9284aa0`; fixture `489e34438e5c3c1ad9f22b066e7e101df4c414f9b99d3184ddbe9103b23ecdef`; oracle output `fd522e3e086263339b00e10b7f29e570f6d913d05c510652f439d79b713478e5`.
  - Exact selected [changelog](https://gitee.com/src-openeuler/kmod/blob/31304415314494864b87d932646a2095eaec2da8/kmod.changes) SHA-256: `61376e8fbbab633648e71214c2ab3e57202d8389e92e92a33f7ee931dd2ccfad`.

- `rpm-base-substring` — OBS `openSUSE:Factory/rpm`, revision `331`, srcmd5 `2ee3f3354969d92047a81ee8f810dc80`; spec `Version: 4.20.1`, `Release: 0`, `License: GPL-2.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/openSUSE:Factory/rpm?expand=1&rev=2ee3f3354969d92047a81ee8f810dc80); [recipe](https://api.opensuse.org/public/source/openSUSE:Factory/rpm/rpm.spec?rev=2ee3f3354969d92047a81ee8f810dc80).
  - Both `rpm.changes` and `python-rpm.changes` match `rpm.changes` as a substring; the shorter exact name wins. Selection: `rpm.changes`.
  - SHA-256: inventory `437521bdd2a9df651fbcc2179b73ac2aa7e4dc3937def9abddbd79911850ba36`; recipe `fdb8f055fa455bb0c3886f0399d07e93e42a70f167eef8be96df18b3bd28bd81`; fixture `1209a16230cae43bfea3da1387c4db933e56f540ae36df93657cf510249a942f`; oracle output `ca7182f78fe8d44cc4d1bdfa1b24d59f86aae64cbb292730caa323c3eb6be76b`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/openSUSE:Factory/rpm/rpm.changes?rev=2ee3f3354969d92047a81ee8f810dc80) SHA-256: `2846df65b25e28ebaa22e04f5965996c8c187d7a35c65c80915b9ddc2e134d7e`.

- `wdisplays-leading-space` — OBS `home:mantarimay:sway/wdisplays`, revision `27`, srcmd5 `084c29608627f1b3c278d5261485dc1c`; spec `Version: 1.1.3`, `Release: 0`, `License: GPL-3.0-or-later`.
  - [Pinned inventory](https://api.opensuse.org/public/source/home:mantarimay:sway/wdisplays?expand=1&rev=084c29608627f1b3c278d5261485dc1c); [recipe](https://api.opensuse.org/public/source/home:mantarimay:sway/wdisplays/wdisplays.spec?rev=084c29608627f1b3c278d5261485dc1c).
  - OBS records a literal leading ASCII space in ` wdisplays.changes`. The raw result is a non-exact substring match, but as a singleton it does not distinguish matching from fallback. Selection: ` wdisplays.changes`.
  - SHA-256: inventory `d0b0f8da5ddfafd9e1e6a2361923238b280512fe9b3d08c66338795c36417c59`; recipe `5e0db465894d53a26a6062351f21b2cdcef5ca08ae59b2ccdb5532f23efbcd22`; fixture `6357c070c12b76d448fe2ff9aedc139c9336bb50c21eb4d92abcef819b00b616`; oracle output `9adca8193239ee09b492011cbf5e3779f999be515d88ceb685e9460e7b0d3bd6`.
  - Exact selected [changelog](https://api.opensuse.org/public/source/home:mantarimay:sway/wdisplays/%20wdisplays.changes?rev=084c29608627f1b3c278d5261485dc1c) SHA-256: `01b79f3f8042b00bee29653f7b2074d7294a6e8f4db884ebdd22c03279974afb`.
