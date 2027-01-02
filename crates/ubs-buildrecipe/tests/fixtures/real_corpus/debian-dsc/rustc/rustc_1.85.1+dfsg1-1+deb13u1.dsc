-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: rustc
Binary: rustc, libstd-rust-1.85, libstd-rust-dev, libstd-rust-dev-windows, libstd-rust-dev-wasm32, rust-gdb, rust-lldb, rust-llvm, rust-doc, rust-src, rust-clippy, rustfmt, rust-analyzer, rust-all, cargo, cargo-doc
Architecture: any all
Version: 1.85.1+dfsg1-1+deb13u1
Maintainer: Debian Rust Maintainers <pkg-rust-maintainers@alioth-lists.debian.net>
Uploaders:  Ximin Luo <infinity0@debian.org>, Sylvestre Ledru <sylvestre@debian.org>, Fabian Grünbichler <debian@fabian.gruenbichler.email>
Homepage: http://www.rust-lang.org/
Standards-Version: 4.7.0
Vcs-Browser: https://salsa.debian.org/rust-team/rust
Vcs-Git: https://salsa.debian.org/rust-team/rust.git
Testsuite: autopkgtest
Testsuite-Triggers: ca-certificates
Build-Depends: debhelper (>= 9), debhelper-compat (= 13), dpkg-dev (>= 1.17.14), python3:native, cargo:native (>= 1.84.0+dfsg) <!pkg.rustc.dlstage0>, rustc:native (>= 1.84.0+dfsg) <!pkg.rustc.dlstage0>, rustc:native (<= 1.85.1++) <!pkg.rustc.dlstage0>, llvm-19-dev:native, llvm-19-tools:native, gcc-mingw-w64-x86-64-posix:native [amd64] <pkg.rustc.windows>, gcc-mingw-w64-i686-posix:native [i386] <pkg.rustc.windows>, libllvm19 (>= 1:19.0.0), libclang-rt-19-dev:native, libclang-rt-19-dev, cmake (>= 3.0), pkgconf:native, pkgconf, zlib1g-dev:native, zlib1g-dev, liblzma-dev:native, bash-completion, libcurl4-openssl-dev | libcurl4-gnutls-dev, libssh2-1-dev, libssl-dev, libsqlite3-dev, libgit2-dev (>= 1.9), libgit2-dev (<< 1.10~~), libhttp-parser-dev, libonig-dev, binutils (>= 2.26) <!nocheck> | binutils-2.26 <!nocheck>, git <!nocheck>, procps <!nocheck>, gdb (>= 7.12) <!nocheck>, curl <pkg.rustc.dlstage0>, ca-certificates <pkg.rustc.dlstage0>
Build-Depends-Indep: wasi-libc (>= 0.0~git20241209.574b88d~~) <!nowasm>, wasi-libc (<= 0.0~git20241209.574b88d++) <!nowasm>, clang-19:native
Package-List:
 cargo deb devel optional arch=any
 cargo-doc deb doc optional arch=all profile=!nodoc
 libstd-rust-1.85 deb libs optional arch=any
 libstd-rust-dev deb libdevel optional arch=any
 libstd-rust-dev-wasm32 deb libdevel optional arch=all profile=!nowasm
 libstd-rust-dev-windows deb libdevel optional arch=amd64,i386 profile=pkg.rustc.windows
 rust-all deb devel optional arch=all
 rust-analyzer deb devel optional arch=any
 rust-clippy deb devel optional arch=any
 rust-doc deb doc optional arch=all profile=!nodoc
 rust-gdb deb devel optional arch=all
 rust-lldb deb devel optional arch=all
 rust-llvm deb devel optional arch=any
 rust-src deb devel optional arch=all
 rustc deb devel optional arch=any
 rustfmt deb devel optional arch=any
Checksums-Sha1:
 af0d5fbe39f5a1097852c697c3b36b40b9940a17 230724 rustc_1.85.1+dfsg1.orig-extra.tar.xz
 58d263f19818a7e256cf2cee3c00b7e2edbf5948 82979912 rustc_1.85.1+dfsg1.orig.tar.xz
 5e5ec2dd701391df3d532c0b65b6a9e452f8d7c1 150364 rustc_1.85.1+dfsg1-1+deb13u1.debian.tar.xz
Checksums-Sha256:
 664df803dead620ebe459dc37fae7a5bc4aabe09d9bae0dd81762ea18225a36d 230724 rustc_1.85.1+dfsg1.orig-extra.tar.xz
 97153151aeee78416f595a4200b17c3713d271960f3bad91a44f2afaf0bb7799 82979912 rustc_1.85.1+dfsg1.orig.tar.xz
 5cd897ba67287ea3d58c2c8f5be6c90c0a3ad7cd890f55e16c595a92a4db352f 150364 rustc_1.85.1+dfsg1-1+deb13u1.debian.tar.xz
Files:
 0697e6e2b9073ef65845af85971053f9 230724 rustc_1.85.1+dfsg1.orig-extra.tar.xz
 33f34b1ab07007016e365c5c0e601771 82979912 rustc_1.85.1+dfsg1.orig.tar.xz
 bb92a7f3c5c487164a71f38b07c38607 150364 rustc_1.85.1+dfsg1-1+deb13u1.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQJVBAEBCgA/FiEEbdkGe7ToK0Amc9ppdh5TKjcTRTAFAmpkVLMhHGRlYmlhbkBm
YWJpYW4uZ3J1ZW5iaWNobGVyLmVtYWlsAAoJEHYeUyo3E0UwzxAQAJvn+dfB+p2B
Z5EgkAhQud0NSu+5pgOiIh3U9Gm0/zFqsw5h4Ch17wvUJ5PJEUj3NF7nKdOvJ9f4
mEQpdWroO0bLKNJfkfxfV+POYZyAwhT3+DdSHDtYTwr/zCOxwx3VeeDa9U1Ibsjt
irSQyDyGws6POsT8/ISxB0ICnL92GCisypS728UlJzB4EIc6zIMbO5dsCsGETDXJ
k4Kn9sQK6TWVzPh2n/JSJib8XeQtpRPEHZoZ4hJSJnrcpowzmgGKwNyM4cGqdtQ+
N1KSzTOX+gvZwmduBlP5IUkE7XHIVNWxbgbwDiyEUt87tfduZxJFRQpxvnf2I6Cr
Jv8+n07Iv8RZ+ngL8mSHtPCrj+X/Q4VlPPH6q0NfotcDL8hTsiKJZIBtwa4Lcz5m
j2lUhYNSy0z6XsG5JEo8z3tW6zNgAmnoI4P4m1/4kZUZ7HvCU+I1AKDlfdDiDEjB
vPGFfmRCZAYKsucu2JdYQvPxA1NP4M0cBKcJylq5lfPOhCgfC1lySHdNBPn1XOx8
S5AK43X4uJaBzJB9AUiUH8crXu4ZGpXDm3TOyHsmKQJNIfvPsK/U24/43YKs/GtG
SeZm9P4q1MTOs3HLt9HYf34ZZ8TmmHh5p/5l6Jdi+QVgGCgyy0YyOmKe/dmSaOd4
SHMve+SKne/Z2EEW1lluHdgNwrQJNj+k
=mMXG
-----END PGP SIGNATURE-----
