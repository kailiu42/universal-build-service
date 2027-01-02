-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: wine
Binary: wine, wine32, wine64, wine32-preloader, wine64-preloader, wine32-tools, wine64-tools, libwine, libwine-dev, wine-binfmt, fonts-wine
Architecture: all i386 armhf amd64 arm64
Version: 10.0~repack-6
Maintainer: Debian Wine Party <debian-wine@lists.debian.org>
Uploaders:  Michael Gilbert <mgilbert@debian.org>, Stephen Kitt <skitt@debian.org>,
Homepage: https://www.winehq.org
Standards-Version: 4.7.0
Vcs-Browser: https://salsa.debian.org/wine-team/wine
Vcs-Git: https://salsa.debian.org/wine-team/wine.git -b debian13-wine10
Build-Depends: debhelper-compat (= 13), lld [armhf arm64], llvm [armhf arm64], clang [armhf arm64], gcc-mingw-w64-i686 [i386], gcc-mingw-w64-x86-64 [amd64], libz-mingw-w64-dev, lzma, flex, bison, quilt, unzip, gettext, pkgconf, icoutils, sharutils, dctrl-tools, imagemagick, librsvg2-bin, fontforge-nox, khronos-api (>= 4.6), unicode-data (>= 15), unicode-data (<< 16), unicode-idna (>= 16), unicode-idna (<< 17), unicode-cldr-core (>= 46), unicode-cldr-core (<< 47), libgl-dev, libxi-dev, libxt-dev, libxmu-dev, libx11-dev, libxext-dev, libxfixes-dev, libxrandr-dev, libavcodec-dev, libxcursor-dev, libxrender-dev, libxkbfile-dev, libxxf86vm-dev, libxxf86dga-dev, libxinerama-dev, libavformat-dev, libglu1-mesa-dev, libxcomposite-dev, libxkbregistry-dev, libxml-libxml-perl, libssl-dev, libv4l-dev, libsdl2-dev, libkrb5-dev, libudev-dev, libpulse-dev, libldap2-dev, unixodbc-dev, libcups2-dev, libcapi20-dev, libvulkan-dev (>= 1.2.189.0), libopenal-dev, libdbus-1-dev, freeglut3-dev, libunwind-dev, libpcap0.8-dev, libasound2-dev, libgphoto2-dev, libosmesa6-dev, libncurses-dev, libwayland-dev, libfreetype-dev, libgnutls28-dev, libpcsclite-dev, libusb-1.0-0-dev, libgettextpo-dev, libfontconfig-dev, ocl-icd-opencl-dev, libgstreamer-plugins-base1.0-dev
Package-List:
 fonts-wine deb fonts optional arch=all
 libwine deb libs optional arch=amd64,i386,armhf,arm64
 libwine-dev deb libdevel optional arch=amd64,i386,armhf,arm64
 wine deb otherosfs optional arch=all
 wine-binfmt deb otherosfs optional arch=all
 wine32 deb otherosfs optional arch=i386,armhf
 wine32-preloader deb otherosfs optional arch=i386,armhf
 wine32-tools deb libdevel optional arch=i386,armhf
 wine64 deb otherosfs optional arch=amd64,arm64
 wine64-preloader deb otherosfs optional arch=amd64,arm64
 wine64-tools deb libdevel optional arch=amd64,arm64
Checksums-Sha1:
 944fe48a5a69fbb9146f07ffc8de420c9c8de4b8 28513816 wine_10.0~repack.orig.tar.xz
 8fb23b03de66a8d45cdab671542bf46197606e77 6215160 wine_10.0~repack-6.debian.tar.xz
Checksums-Sha256:
 e87ff2971c9b2e79fc63341f044d7513e66f3c3782b49609746428caa87c6ee6 28513816 wine_10.0~repack.orig.tar.xz
 2a8343e7da627528a348e591fcf4531a9935512d771f896226b5f375d4898679 6215160 wine_10.0~repack-6.debian.tar.xz
Files:
 5345887162e68149321dbacc932f3311 28513816 wine_10.0~repack.orig.tar.xz
 7ed797b2c17c5c297f292317b82c4c9d 6215160 wine_10.0~repack-6.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQJFBAEBCgAvFiEEnPVX/hPLkMoq7x0ggNMC9Yhtg5wFAmhdhM8RHHNraXR0QGRl
Ymlhbi5vcmcACgkQgNMC9Yhtg5zfuA//WpbPvPcYSgTxFYeXiGKFvCzxKJTFqkQT
1nlsf8m+J/QnKzqMBXGoXc0sBd9T0ngTzwxNwdUTyIrJ4oe3rmzbjnf34IzlxVqg
JhomEdaW0lbJ2zZhIEG+o3GYPHaKe+rjsUaIMZA7c5D26STBnNuwCnlDM8FPeUOJ
dJiS7XMoVer7G/tjKiuvqZjJmOQxg3w9MG7jZQpIWKwQlEQk1i/W4Hhne9Oj1vlL
QGhgKguMViv3lilE0APSpXiE2k2L4a+KvVS6C/S17Xrgb03koTRZMcYqGoUWq7A1
VwNQKfwnNjZSsszcoj0P2xtK9EQcz9mesHaLrhaQpQRECkkkXr4Vjv953SRz7oX1
PwifOnE2y66e96g9meq6tHstQ+9eI5NLlPQuFcGrTep4XDFwiUUS8z8uVzhTOj2g
bjuziwsa7n7imafNicUihBFMZNss3hpn7QkfWrXcjaRgLbBLiUbLDoMapJgsRSvo
PfO0xTDFLygIF5EjfkPu5dEy9VAofN9uPJL+tt/5/iUmwR9OVej2zk9wyEH4ht2A
nXdLAp+DiansRWc4Vmt+qJZxEOmG/9ppSMuRG4Wy9HOYmg3o4UCWpMVYzHvD//+J
sqm3DcLCg6jWrM3X/2dZkLI3DZvQAFScnt1q5vMk7nzt0KUcjjgJ5wOSQe96zB+i
vuGy+ZWzLiI=
=zryE
-----END PGP SIGNATURE-----
