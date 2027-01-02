# Alpine Helm APKBUILD

- Upstream: [alpinelinux/aports `community/helm/APKBUILD`](https://github.com/alpinelinux/aports/blob/76769759d295378b24d0ed9a9d252dfe525cf1c0/community/helm/APKBUILD)
- Commit: `76769759d295378b24d0ed9a9d252dfe525cf1c0`
- Package version: `3.18.0-r0`
- Upstream SHA-256: `1c02dbec7145ff2d381b587818e465a5d1e8488ff51092110aeae7bb80e6a0b9`
- Fixture SHA-256: `1718f8c7a62c2f467169995dc2e85db80ee8c5f72377bb9aa08117ec9bbc8a5e`

The fixture concatenates upstream lines 1–45 and 66–69 verbatim, including
the blank separator after `export GOFLAGS`. Lines 46–65, containing the
`build()`, `check()`, and `package()` definitions and their bodies, are
omitted because those commands are unrelated to this metadata parser
regression. The fixture keeps the original `case` comments and checksum
metadata.
