-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: postgresql-17
Binary: libpq-dev, libpq5, libecpg6, libecpg-dev, libecpg-compat3, libpgtypes3, postgresql-17, postgresql-client-17, postgresql-server-dev-17, postgresql-doc-17, postgresql-plperl-17, postgresql-plpython3-17, postgresql-pltcl-17
Architecture: any all
Version: 17.12-0+deb13u1
Maintainer: Debian PostgreSQL Maintainers <team+postgresql@tracker.debian.org>
Uploaders: Martin Pitt <mpitt@debian.org>, Peter Eisentraut <petere@debian.org>, Christoph Berg <myon@debian.org>
Homepage: http://www.postgresql.org/
Standards-Version: 4.5.0
Vcs-Browser: https://salsa.debian.org/postgresql/postgresql
Vcs-Git: https://salsa.debian.org/postgresql/postgresql.git -b 17
Testsuite: autopkgtest
Testsuite-Triggers: build-essential, debhelper, fakeroot, hunspell-en-us, iproute2, locales-all, logrotate, netcat-openbsd, perl, procps, tzdata, tzdata-legacy
Build-Depends: autoconf, bison, clang [!alpha !hppa !hurd-amd64 !hurd-i386 !ia64 !kfreebsd-amd64 !kfreebsd-i386 !loong64 !m68k !powerpc !riscv64 !sh4 !sparc64 !x32] <!pkg.postgresql.nollvm>, debhelper-compat (= 13), dh-exec (>= 0.13~), docbook-xml, docbook-xsl (>= 1.77), dpkg-dev (>= 1.16.1~), flex, gdb <!nocheck>, gettext, libicu-dev, libio-pty-perl <!nocheck>, libkrb5-dev, libldap2-dev, liblz4-dev, libpam0g-dev | libpam-dev, libperl-dev, libreadline-dev, libselinux1-dev [linux-any], libssl-dev, libsystemd-dev [linux-any], libxml2-dev, libxml2-utils, libxslt1-dev, libzstd-dev (>= 1.4.0) <!pkg.postgresql.nozstd>, llvm-dev [!alpha !hppa !hurd-amd64 !hurd-i386 !ia64 !kfreebsd-amd64 !kfreebsd-i386 !loong64 !m68k !powerpc !riscv64 !sh4 !sparc64 !x32] <!pkg.postgresql.nollvm>, lz4 | liblz4-tool, mawk, openssl, perl (>= 5.8), pkgconf, postgresql-common-dev, python3-dev, systemtap-sdt-dev [linux-any], tcl-dev, tzdata <!nocheck>, tzdata-legacy <!nocheck> | tzdata (<< 2023c-8) <!nocheck>, uuid-dev, xsltproc, zlib1g-dev | libz-dev, zstd (>= 1.4.0) <!pkg.postgresql.nozstd>
Package-List:
 libecpg-compat3 deb libs optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 libecpg-dev deb libdevel optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 libecpg6 deb libs optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 libpgtypes3 deb libs optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 libpq-dev deb libdevel optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 libpq5 deb libs optional arch=any profile=!pkg.postgresql.nolibpkgs profile:v1=!pkg.postgresql.nolibpkgs
 postgresql-17 deb database optional arch=any
 postgresql-client-17 deb database optional arch=any
 postgresql-doc-17 deb doc optional arch=all profile=!nodoc profile:v1=!nodoc
 postgresql-plperl-17 deb database optional arch=any
 postgresql-plpython3-17 deb database optional arch=any
 postgresql-pltcl-17 deb database optional arch=any
 postgresql-server-dev-17 deb libdevel optional arch=any
Checksums-Sha1:
 03ddf5cfde1969b12940c5324ea546fb35f83a36 22292547 postgresql-17_17.12.orig.tar.bz2
 757388b67263af836a164daeac53e7e968737fd4 35996 postgresql-17_17.12-0+deb13u1.debian.tar.xz
Checksums-Sha256:
 9cf136a703d8ee2f83465c43be4e9e8e7930c82b0bfba13be7e2537be769ac55 22292547 postgresql-17_17.12.orig.tar.bz2
 2e02b8b27ec24abf8ee8ed3395703b02708bdf35284b65b254e84bc27351b5b6 35996 postgresql-17_17.12-0+deb13u1.debian.tar.xz
Files:
 2e82313ca27317b2a6c7fef34c50f3f4 22292547 postgresql-17_17.12.orig.tar.bz2
 3267ad8292968689726456bec3735ee4 35996 postgresql-17_17.12-0+deb13u1.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQIzBAEBCgAdFiEEXEj+YVf0kXlZcIfGTFprqxLSp64FAmr02HMACgkQTFprqxLS
p65skg//dQSN3gaUD/jlB+i0XZAeCSQwxF8ny3/RSrLv4IpR54sk2ZlOtl1riD++
+cZO2kyjDCOvvgI2yMTxeDsUR3EuhLC6GfPzywhivTp/gMitnbO8XSH/pz+hSLOC
wbYbrL8L6yE2WRG08uMAAG1MDFZEx5P54j3BXnFF6J5xD+kC/9E3KeiYoLE7VW/E
aiHd3SBwG0ZtweRr3qEHPDzHR5VFNq0wmMvEAhpUsbQQoYIwH4SJVh7Z+NKd23u1
rJNoZgWolY81LVVbnc3V/Xd0bdiEFpOlsCdscgk1aN5VL/mduwzvYK49FiNyTnvk
i5jS+e1vlVwNukq2SRasdOFGieuqA0Lt+67QGH5i+mZwp+E1Qqvl1Kbvkuxo7bc8
ivRisZKFoS0ADCJzRg0tKnh9GNvP+uKwNh8PWXR3/bwdXlDbJNm8Ai9Ob1XxCc+q
ac+GFHbd0YxpyX87u8vj9OdcpSuPGDnAuIuoySpGZ2AjbPapgNhbjLwBFxOC4AC0
peWkNup9NUI9y9n5TSJWSOCug4CZfWzZfSLXeGt/0xZ/ZLYozGn2Eg+I9Zjs5t24
I8WFEoI08tl4JCdKWR+DRgix/Rt/25zTuXA1NEOQ+Jh+D9Tnqhr/6ylD3Lvped6E
Z5+n++GR39jutoiltJe7JrhxwMDp2J/9E571CFxhkka3KDmAGg8=
=lTEg
-----END PGP SIGNATURE-----
