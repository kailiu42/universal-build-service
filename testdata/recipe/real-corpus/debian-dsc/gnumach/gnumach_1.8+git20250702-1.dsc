-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: gnumach
Binary: gnumach-image-1-486, gnumach-image-1-amd64, gnumach-image-1-xen-486, gnumach-image-1-486-pae, gnumach-image-1-486-smp, gnumach-image-1-xen-amd64, gnumach-image-1.8-486-up, gnumach-image-1.8-amd64-up, gnumach-image-1.8-xen-486, gnumach-image-1.8-486-pae, gnumach-image-1.8-486-smp, gnumach-image-1.8-xen-amd64, kernel-image-1.8-486-di, kernel-image-1.8-amd64-di, kernel-image-1.8-xen-486-di, kernel-image-1.8-xen-amd64-di, gnumach-image-1.8-486-up-dbg, gnumach-image-1.8-amd64-up-dbg, gnumach-image-1.8-xen-486-dbg, gnumach-image-1.8-486-pae-dbg, gnumach-image-1.8-486-smp-dbg, gnumach-image-1.8-xen-amd64-dbg, gnumach-common, gnumach-dev
Architecture: any-i386 any-amd64 any-arm64
Version: 2:1.8+git20250702-1
Maintainer: GNU Hurd Maintainers <debian-hurd@lists.debian.org>
Uploaders: Samuel Thibault <sthibault@debian.org>
Homepage: https://www.gnu.org/software/hurd/microkernel/mach/gnumach.html
Standards-Version: 4.6.1
Vcs-Browser: https://salsa.debian.org/hurd-team/gnumach
Vcs-Git: https://salsa.debian.org/hurd-team/gnumach.git
Testsuite: autopkgtest
Testsuite-Triggers: @builddeps@
Build-Depends: debhelper-compat (= 13), mig-for-host (>= 1.8+git20231217~) <!stage1>, sharutils, autoconf, automake, texinfo, parallel [i386 amd64] <!nocheck>, qemu-system-i386 [i386] <!nocheck>, qemu-system-amd64 [amd64] <!nocheck>, grub-pc-bin [any-i386 any-amd64] <!nocheck>, grub-common [any-i386 any-amd64] <!nocheck>, xorriso [any-i386 any-amd64] <!nocheck>
Package-List:
 gnumach-common deb devel optional arch=any-i386,any-amd64 profile=!stage1
 gnumach-dev deb devel optional arch=any-i386,any-amd64,any-arm64
 gnumach-image-1-486 deb kernel optional arch=any-i386 profile=!stage1
 gnumach-image-1-486-pae deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.nopae,!pkg.gnumach.onlyup
 gnumach-image-1-486-smp deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.nosmp,!pkg.gnumach.onlyup
 gnumach-image-1-amd64 deb kernel optional arch=any-amd64 profile=!stage1
 gnumach-image-1-xen-486 deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 gnumach-image-1-xen-amd64 deb kernel optional arch=any-amd64 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 gnumach-image-1.8-486-pae deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.nopae,!pkg.gnumach.onlyup
 gnumach-image-1.8-486-pae-dbg deb debug optional arch=any-i386 profile=!stage1,!pkg.gnumach.nodbg,!pkg.gnumach.nopae,!pkg.gnumach.onlyup
 gnumach-image-1.8-486-smp deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.nosmp,!pkg.gnumach.onlyup
 gnumach-image-1.8-486-smp-dbg deb debug optional arch=any-i386 profile=!stage1,!pkg.gnumach.nodbg,!pkg.gnumach.nosmp,!pkg.gnumach.onlyup
 gnumach-image-1.8-486-up deb kernel optional arch=any-i386 profile=!stage1
 gnumach-image-1.8-486-up-dbg deb debug optional arch=any-i386 profile=!stage1,!pkg.gnumach.nodbg
 gnumach-image-1.8-amd64-up deb kernel optional arch=any-amd64 profile=!stage1
 gnumach-image-1.8-amd64-up-dbg deb debug optional arch=any-amd64 profile=!stage1,!pkg.gnumach.nodbg
 gnumach-image-1.8-xen-486 deb kernel optional arch=any-i386 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 gnumach-image-1.8-xen-486-dbg deb debug optional arch=any-i386 profile=!stage1,!pkg.gnumach.nodbg,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 gnumach-image-1.8-xen-amd64 deb kernel optional arch=any-amd64 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 gnumach-image-1.8-xen-amd64-dbg deb debug optional arch=any-amd64 profile=!stage1,!pkg.gnumach.nodbg,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 kernel-image-1.8-486-di udeb debian-installer optional arch=hurd-i386 profile=!stage1,!pkg.gnumach.onlyup
 kernel-image-1.8-amd64-di udeb debian-installer optional arch=hurd-amd64 profile=!stage1,!pkg.gnumach.onlyup
 kernel-image-1.8-xen-486-di udeb debian-installer optional arch=hurd-i386,hurd-amd64 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
 kernel-image-1.8-xen-amd64-di udeb debian-installer optional arch=hurd-amd64 profile=!stage1,!pkg.gnumach.noxen,!pkg.gnumach.onlyup
Checksums-Sha1:
 9e9b6d29fa608cff8b646737bdbeed74126bf571 2935844 gnumach_1.8+git20250702.orig.tar.xz
 08d9c60395b0f6068615a2fbedb07e36909b7274 30672 gnumach_1.8+git20250702-1.debian.tar.xz
Checksums-Sha256:
 aee0e4861a88adfee9f2d2cbf035a535a563125b5fb8247afed1967731662cef 2935844 gnumach_1.8+git20250702.orig.tar.xz
 8d68776085d5989fd82ceee8e9a4013c84078f6e061c47e3374544c5fe84d613 30672 gnumach_1.8+git20250702-1.debian.tar.xz
Files:
 7ec85cff8a7b32561cd6ed4087e4e1ec 2935844 gnumach_1.8+git20250702.orig.tar.xz
 184b40f34a7d3e243873fbd97054222a 30672 gnumach_1.8+git20250702-1.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQIzBAEBCgAdFiEEZTSF1IMOAGwT71n/aHTOWK4tfj8FAmhkf0YACgkQaHTOWK4t
fj+VKQ/9Gjd8D/x7lL2RLwmCYEMT51qm3tMx7GLz1lGaVzEZyYeLQ+95M3SUuJ+W
0a7v6BjsECaWqAV5iHEY0PGaeO0eU7+/E2u6XMtpI0cn/ZoI0orgBK9ADcaMtf6y
5301g2rvGeN/WK0DlNb+Dayav8CXXapvd0nRt6RcsVyFhxDBvzhbyT7orxnmwg0p
BZlIKcChR6EBSBeIIM5Hl1HtOPFC3uAQd/3JZO9EQsgQvFmZqFNULdTyYTj59FcB
8Xw0FuHh92yauLoHAyyXipnWDHRfEQjQF2yIx8ujP2u0X85H0WiXV5FHLTC6/SGN
vLOE8zJ1B5uYYk1+a0QZ90hDPX/DebLMXdUIJWW26HrquSaK9PrTfK5GzVDwHF1q
8RNYfWUZoFR5Xz0vCYcjKqZgDFW0K8ra5XxqTpJC6dlCWnV8/xLJkxh7HtdywP85
c0G5pmfo1yqYSqnzqhSy1YE71lerTcj/BgfOvEa9zSsEqVLoyIYCkHWMR98PRQJo
5qCQXwZMeUk8JdZVBnU8C+6tHaZfXkNX1CEzrvGCtgMIxGGDjscLhr6bEnuplUA6
vbvrK7svMAmEivNnFK+f0gHkM+r82kIniOpHDSuJqZm0F76ticzsNUFSuocNQm9D
punbyz6d3Jwxa+PQtQ4cwOV564YcOoSAeflJ5FeebgPWUjf7xGQ=
=7LC9
-----END PGP SIGNATURE-----
