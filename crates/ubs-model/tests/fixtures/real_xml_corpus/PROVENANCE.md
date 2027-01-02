# OBS XML corpus provenance

The openSUSE fixtures reproduce public OBS build facts: identifiers, references,
versions, flags, and configuration values. They contain no package source.
The OBS terms are not treated as a general grant to redistribute user uploads,
and an RPM license tag is not assumed to license its packaging files. The
repository license covers our test code and the curation of the factual excerpts.

The `euler-*` documents come from the official openEuler 24.03 LTS `obs_meta`
archive, pinned to `fe240c6515e4223e83aaeb352c0bdf9f965520dc`. They retain
the archive's [MulanPSL-2.0 license](LICENSE-MulanPSL-2.0). The openEuler
kernel `_service` is a known policy difference: its XML is valid upstream,
but it is not an accepted UBS execution plan. It does not count as a positive
round-trip sample. The authored edge cases in the Rust tests are synthetic and
do not count as upstream fixtures.

| Fixture | OBS origin (observed 2027-01-02) | Package version or project scope | Excerpt |
| --- | --- | --- | --- |
| `euler-baseos-project-meta.xml` | [openEuler 24.03 LTS BaseOS `_meta`](https://gitee.com/src-openeuler/obs_meta/blob/fe240c6515e4223e83aaeb352c0bdf9f965520dc/OBS_PRJ_meta/openEuler-24.03-LTS/openEuler:24.03:LTS:selfbuild:BaseOS) | Project | Unchanged. |
| `euler-epol-project-meta.xml` | [openEuler 24.03 LTS Epol `_meta`](https://gitee.com/src-openeuler/obs_meta/blob/fe240c6515e4223e83aaeb352c0bdf9f965520dc/OBS_PRJ_meta/openEuler-24.03-LTS/openEuler:24.03:LTS:Epol) | Project | Drop spaces after the final newline. |
| `euler-kernel-service.xml` | [openEuler 24.03 LTS kernel `_service`](https://gitee.com/src-openeuler/obs_meta/blob/fe240c6515e4223e83aaeb352c0bdf9f965520dc/openEuler-24.03-LTS/openEuler:24.03:LTS/kernel/_service) | `kernel`, release branch; no RPM version in archive | Unchanged. |
| `euler-lts-project-meta.xml` | [openEuler 24.03 LTS `_meta`](https://gitee.com/src-openeuler/obs_meta/blob/fe240c6515e4223e83aaeb352c0bdf9f965520dc/OBS_PRJ_meta/openEuler-24.03-LTS/openEuler:24.03:LTS) | Project | Drop spaces after the final newline. |
| `leap-backports-project-meta.xml` | [Leap 16.0 Backports project `_meta`](https://api.opensuse.org/public/source/openSUSE:Backports:SLE-16.0/_meta) | Project | Keep the same group in two roles, the complete publish/debuginfo rules and repository paths; omit other roles and architectures. |
| `leap-box2d-link.xml` | [Leap 16.0 FactoryCandidates Box2D `_link`, rev 1](https://api.opensuse.org/public/source/openSUSE:Leap:16.0:FactoryCandidates/Box2D/_link?rev=1) | `Box2D` 2.4.1 | Unchanged. |
| `leap-kiwi-multibuild.xml` | [Leap 16.0 Images kiwi-templates-Minimal `_multibuild`, rev 18](https://api.opensuse.org/public/source/openSUSE:Leap:16.0:Images/kiwi-templates-Minimal/_multibuild?rev=18) | `kiwi-templates-Minimal` 16.0 | All active flavors; keep one commented-out flavor but not the prose comment. |
| `leap-project-meta.xml` | [Leap 16.0 web UI `_meta`](https://build.opensuse.org/projects/openSUSE:Leap:16.0/meta) | Project | Omit selected roles and architectures and the final `images` repository. The web UI retains `scmsync`, which is absent from the public source API response. |
| `leap-thunderbird-constraints.xml` | [Leap 16.0 FactoryCandidates MozillaThunderbird `_constraints`](https://api.opensuse.org/public/source/openSUSE:Leap:16.0:FactoryCandidates/MozillaThunderbird/_constraints?rev=985a432760dc5527ef1933ee698cce98) | `MozillaThunderbird` 128.6.0 | Keep defaults and PowerPC memory and memory-per-job override. |
| `slfo-firefox-constraints.xml` | [SLFO 1.2 MozillaFirefox `_constraints`, rev 25](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/MozillaFirefox/_constraints?rev=25) | `MozillaFirefox` 153.9.0 | Keep default requirements and the first two overrides. |
| `slfo-glib2-service.xml` | [SLFO 1.2 glib2 `_service`, rev 6](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/glib2/_service?rev=6) | `glib2` 2.84.4 | All four steps and their modes; omit the version transformations and a commented parameter. |
| `slfo-imagemagick-buildinfo.xml` | [SLFO 1.2 ImageMagick standard/x86_64 `_buildinfo`](https://api.opensuse.org/public/build/SUSE:SLFO:1.2/standard/x86_64/ImageMagick/_buildinfo) | `ImageMagick` 7.1.2.0, rev 15, release `160000.15.1` | Keep the first two subpackages, two dependencies with distinct install flags, and the repository path. |
| `slfo-imagemagick-multibuild.xml` | [SLFO 1.2 ImageMagick `_multibuild`, rev 15](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/ImageMagick/_multibuild?rev=15) | `ImageMagick` 7.1.2.0 | All four legacy package entries. |
| `slfo-imagemagick-package-meta.xml` | [SLFO 1.2 ImageMagick `_meta`](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/ImageMagick/_meta) | `ImageMagick`, unversioned metadata | Name, project and URL. |
| `slfo-kernel-constraints.xml` | [SLFO 1.2 kernel-source `_constraints`, rev 21](https://api.opensuse.org/public/source/SUSE:SLFO:1.2/kernel-source/_constraints?rev=21) | `kernel-source` 6.12.0 | Keep the x86/RISC-V jobs rule and the two sandbox overrides, including every selector in these rules. |
| `tools-python-pbr-doc-link.xml` | [openSUSE Tools python-pbr-doc `_link`, rev 3](https://api.opensuse.org/public/source/openSUSE:Tools/python-pbr-doc/_link?rev=3) | `python-pbr-doc`, unversioned link in a rolling project | Unchanged. Used for SCM normalization and not counted towards Leap 16.0/SLFO coverage. |

SHA-256 of the checked-in fixture bytes:

```text
e3f6f6008b58e7d6bccf130ffbd51bea36ec65d1ebfc7ff37e2b67b80d0890e6  euler-baseos-project-meta.xml
dcaf263dc86d9046bf5e21f45eb518e17728ea479d71259396a5f241f7d3e306  euler-epol-project-meta.xml
1e5c334061a23a495b423669e7f0c762ffbd09f361d6099c7f44af1289992854  euler-kernel-service.xml
158a35e59508c69ee9ea8ccf79889d4986bc7bb71e1d91149180134f5713619e  euler-lts-project-meta.xml
fefa88d45e205c8777f4bf78ce6b8ba4db06e23ae3eae5dc28f1f97d9b6eb0f8  leap-backports-project-meta.xml
6329a336dcc9235ea34efea98f003be3eb0bddbf9a981fbf4209a02bf6c61092  leap-box2d-link.xml
dac541b8fbc09d391046e8b918ef98858000723042f8b7a83495846bf1a81d6d  leap-kiwi-multibuild.xml
cd578ceb58b187ee45135b456e65199ea2b0b2f966e4f83c84dcc18db2955753  leap-project-meta.xml
0dfd1410bd0fd454ec0ed7666f08a53846be074bd24dd1ffdd6df95a5b2c8af8  leap-thunderbird-constraints.xml
15e4a54c31a7e038bfa8edeebba656cf9fe2b30cabc2ef173920d9b94e53a8ce  slfo-firefox-constraints.xml
3dc18346d36a93b783225975cd4e45aa4a93482fe2f60ccecc31ed7e159efc0b  slfo-glib2-service.xml
9cdfeacbb29b59d53ce50023c196bb4797f8721c28e8397e713d892eb8b2d0ae  slfo-imagemagick-buildinfo.xml
8dc7b510404054d798ca6155349329a47ca9fa26831031b729b04104ba7ef6fb  slfo-imagemagick-multibuild.xml
ddc9e6dafcb8011669af5bee5c3c6d958e464c12ffe9b13ca8f7deb8168e77dc  slfo-imagemagick-package-meta.xml
b7b01cc917752ee218265194604f7c67642e8c621f1c565a87f78be2ff23d988  slfo-kernel-constraints.xml
4b3b23f1179e27030744dcc62ab1d2421578cfad221d6665d73060977fc1d1ce  tools-python-pbr-doc-link.xml
```
