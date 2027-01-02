# Source-package acceptance corpus

The default acceptance tests are offline. The two per-distribution indexes
bind each sample to its upstream revision and list the SHA-256 of every
recorded artifact:

- [openSUSE](opensuse/PROVENANCE.md): directory and expansion responses from
  the public OBS API, with pinning and file-retention notes.
- [openEuler 24.03 LTS](openeuler/PROVENANCE.md): Git revisions from the distro's
  `src-openeuler` packaging repositories. The former public OBS endpoint is
  unavailable. These directory listings and commitinfo expectations come from
  the pinned openSUSE OBS Perl oracle, not live openEuler OBS responses.

`upstream.xml` records file names, lengths, and MD5s. `expanded.xml` is a recorded
OBS expanded directory, where available. `files/` preserves a complete raw
revision; `metadata/` preserves independently selected protocol control files.
Manifest-only samples do not contain a copy of the referenced source archives.
All retained package content is subject to this repository's fixture license
boundary; license labels and omissions are documented per sample.
