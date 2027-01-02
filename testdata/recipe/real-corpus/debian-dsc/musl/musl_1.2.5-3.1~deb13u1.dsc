-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: musl
Binary: musl, musl-dev, musl-tools
Architecture: arm64 musl-linux-arm64 armel armhf musl-linux-armhf i386 musl-linux-i386 amd64 musl-linux-amd64 loong64 musl-linux-loong64 m68k musl-linux-m68k mips musl-linux-mips mipsel musl-linux-mipsel mips64el musl-linux-mips64el s390x musl-linux-s390x sh4 musl-linux-sh4 ppc64el musl-linux-ppc64el riscv64 musl-linux-riscv64
Version: 1.2.5-3.1~deb13u1
Maintainer: Reiner Herrmann <reiner@reiner-h.de>
Homepage: https://musl.libc.org/
Standards-Version: 4.7.2
Vcs-Browser: https://salsa.debian.org/reiner/musl
Vcs-Git: https://salsa.debian.org/reiner/musl.git
Testsuite: autopkgtest
Testsuite-Triggers: binutils, build-essential, file
Build-Depends: debhelper-compat (= 13), gcc-aarch64-linux-gnu [arm64], gcc-arm-linux-gnueabi [armel], gcc-arm-linux-gnueabihf [armhf], gcc-i686-linux-gnu [i386], gcc-loongarch64-linux-gnu [loong64], gcc-m68k-linux-gnu [m68k], gcc-mips-linux-gnu [mips], gcc-mips64el-linux-gnuabi64 [mips64el], gcc-mipsel-linux-gnu [mipsel], gcc-powerpc64le-linux-gnu [ppc64el], gcc-riscv64-linux-gnu [riscv64], gcc-s390x-linux-gnu [s390x], gcc-sh4-linux-gnu [sh4], gcc-x86-64-linux-gnu [amd64]
Package-List:
 musl deb libs optional arch=arm64,musl-linux-arm64,armel,armhf,musl-linux-armhf,i386,musl-linux-i386,amd64,musl-linux-amd64,loong64,musl-linux-loong64,m68k,musl-linux-m68k,mips,musl-linux-mips,mipsel,musl-linux-mipsel,mips64el,musl-linux-mips64el,s390x,musl-linux-s390x,sh4,musl-linux-sh4,ppc64el,musl-linux-ppc64el,riscv64,musl-linux-riscv64
 musl-dev deb libdevel optional arch=arm64,musl-linux-arm64,armel,armhf,musl-linux-armhf,i386,musl-linux-i386,amd64,musl-linux-amd64,loong64,musl-linux-loong64,m68k,musl-linux-m68k,mips,musl-linux-mips,mipsel,musl-linux-mipsel,mips64el,musl-linux-mips64el,s390x,musl-linux-s390x,sh4,musl-linux-sh4,ppc64el,musl-linux-ppc64el,riscv64,musl-linux-riscv64
 musl-tools deb devel optional arch=amd64,arm64,armel,armhf,i386,loong64,m68k,mips,mips64el,mipsel,ppc64el,riscv64,s390x,sh4
Checksums-Sha1:
 36210d3423172a40ddcf83c762207c5f760b60a6 1080786 musl_1.2.5.orig.tar.gz
 fec06dab23edbbc33612205bc80e537f8e937b49 490 musl_1.2.5.orig.tar.gz.asc
 bbd444e005188fe6c44e5a72f7ad26afe1ba36de 29056 musl_1.2.5-3.1~deb13u1.debian.tar.xz
Checksums-Sha256:
 a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4 1080786 musl_1.2.5.orig.tar.gz
 d9030116fd03e4acfa0b665a13a5de46110296b4e30bb8e67be1f08af29f6306 490 musl_1.2.5.orig.tar.gz.asc
 46fdfb271edc2f035d8d4063ff2e299734409693e781e69e4b77e0a9a495072e 29056 musl_1.2.5-3.1~deb13u1.debian.tar.xz
Files:
 ac5cfde7718d0547e224247ccfe59f18 1080786 musl_1.2.5.orig.tar.gz
 52945accececaefa1fb269f95eb152b2 490 musl_1.2.5.orig.tar.gz.asc
 778daa9b6ea8b1beb482e79477729e45 29056 musl_1.2.5-3.1~deb13u1.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQIzBAEBCgAdFiEEOvp1f6xuoR0v9F3wiNJCh6LYmLEFAmn/dM8ACgkQiNJCh6LY
mLHNSQ/8CY6uWeQAmvCRUfLIRmWMLFC0YsZTgxfTnFmeQb/VsJKHMCXyz3iH1pzh
zT/1VfUvwemOqF+ooGogU6BGQQO0OLtmT1QQxCtVaejc64yi0OYv3TVldb6JXbz+
3gEQlfKLPWIqf/Pw6/IAh6Ais3TUbTEIRo4GsNz1UHpMg5011MAymqOA8ovsGk8b
ypgWUVz5hJMz/XqybXfd5/Kd4Aupa+NWXJM96vYpeu94veEseHgkH1oQ45fld5uj
uHxwG3utGy2QDRyzsJ/aoyAN+6h0ZFdFn2FLduc4g4uzHQBMcefmXuGgzSaleIjf
ThHRrL/79lo47XQksq21mqmxxpBh52kFL0KTzXyLUrkyNP+8ALgayi4ARpknHk8X
toA0d6fomXiFBh/zeZv5D0uwZt77HNNuawBFpJcv5XVjVZFyE8p5h3fsk5HnYV3C
7kU7MVyMiJqVaohtXBUHWdA9Yeam0YuFHLy30glh+2hpbg8YMo4JpCpWTeIAVhtv
YEEMlFcbY29P462URvgaqyyIFtIZdPJCkRgDUKMmTY5a5UwkcgwR29e7lYJYutzS
9gPqtaYjUXO6+vVYfYflms8HrVVHT3tEztsWXUx/QuKYB9dmPfuT7FbiCnPaGbcT
Se0fTd4J1aPaz6sov7HFuPx49skVvO34IPmDtVewlIW39riZyY4=
=yvHO
-----END PGP SIGNATURE-----
