-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: mesa
Binary: libxatracker2, libxatracker-dev, libd3dadapter9-mesa, libd3dadapter9-mesa-dev, libgbm1, libgbm-dev, libegl-mesa0, libegl1-mesa-dev, libgles2-mesa-dev, libglx-mesa0, libgl1-mesa-dri, libgl1-mesa-dev, mesa-common-dev, mesa-libgallium, libosmesa6, libosmesa6-dev, mesa-teflon-delegate, mesa-va-drivers, mesa-vdpau-drivers, mesa-vulkan-drivers, mesa-opencl-icd, mesa-drm-shim
Architecture: any
Version: 25.0.7-2+deb13u1
Maintainer: Debian X Strike Force <debian-x@lists.debian.org>
Uploaders: Andreas Boll <aboll@debian.org>
Homepage: https://mesa3d.org/
Standards-Version: 4.1.4
Vcs-Browser: https://salsa.debian.org/xorg-team/lib/mesa
Vcs-Git: https://salsa.debian.org/xorg-team/lib/mesa.git
Testsuite: autopkgtest
Testsuite-Triggers: build-essential, pkg-config
Build-Depends: debhelper-compat (= 13), directx-headers-dev (>= 1.614.1) [linux-amd64 linux-arm64], flatbuffers-compiler [linux-arm64], glslang-tools [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], spirv-tools (>= 2024.4~rc1) [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], meson (>= 1.4.0), pkgconf, libdrm-dev (>= 2.4.121), libx11-dev, libxxf86vm-dev, libexpat1-dev, libflatbuffers-dev [linux-arm64], libsensors-dev [!hurd-any], libxfixes-dev, libxext-dev, libva-dev (>= 1.6.0) [linux-any] <!pkg.mesa.nolibva>, libvdpau-dev (>= 1.5) [linux-any], libvulkan-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], x11proto-dev, linux-libc-dev (>= 2.6.31) [linux-any], libx11-xcb-dev, libxcb-dri2-0-dev (>= 1.8), libxcb-glx0-dev (>= 1.8.1), libxcb-xfixes0-dev, libxcb-dri3-dev, libxcb-present-dev, libxcb-randr0-dev, libxcb-shm0-dev, libxcb-sync-dev, libxrandr-dev, libxshmfence-dev (>= 1.1), libxtensor-dev [linux-arm64], libzstd-dev, python3, python3-mako, python3-ply, python3-yaml, python3-pycparser [arm64 armhf], python3-setuptools, flex, bison, libelf-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], libwayland-dev (>= 1.15.0) [linux-any], libwayland-egl-backend-dev (>= 1.15.0) [linux-any], llvm-19-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], libclang-19-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], libclang-cpp19-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], libclc-19-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], libclc-19 [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], wayland-protocols (>= 1.38), zlib1g-dev, libglvnd-core-dev (>= 1.3.2), valgrind [amd64 arm64 armhf i386 mips64el powerpc ppc64 ppc64el s390x], rustc (>= 1.78) [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x x32], rustfmt [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x x32], bindgen (>= 0.66.1~) [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x x32], cbindgen [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x x32], llvm-spirv-19 [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x x32], libllvmspirvlib-19-dev [amd64 arm64 armel armhf i386 loong64 mips64el powerpc ppc64 ppc64el riscv64 s390x sparc64 x32], librust-paste-dev [amd64 arm64 armhf i386 ppc64 riscv64 x32], librust-syn-dev (>= 2.0.48) [amd64 arm64 armhf i386 ppc64 riscv64 x32]
Package-List:
 libd3dadapter9-mesa deb libs optional arch=amd64,arm64,armel,armhf,i386
 libd3dadapter9-mesa-dev deb libdevel optional arch=amd64,arm64,armel,armhf,i386
 libegl-mesa0 deb libs optional arch=any
 libegl1-mesa-dev deb libdevel optional arch=any
 libgbm-dev deb libdevel optional arch=linux-any
 libgbm1 deb libs optional arch=linux-any
 libgl1-mesa-dev deb oldlibs optional arch=any
 libgl1-mesa-dri deb libs optional arch=any
 libgles2-mesa-dev deb oldlibs optional arch=any
 libglx-mesa0 deb libs optional arch=any
 libosmesa6 deb libs optional arch=any
 libosmesa6-dev deb libdevel optional arch=any
 libxatracker-dev deb libdevel optional arch=amd64,i386,x32
 libxatracker2 deb libs optional arch=amd64,i386,x32
 mesa-common-dev deb libdevel optional arch=any
 mesa-drm-shim deb libs optional arch=amd64,arm64,armel,armhf,i386,mips64el,powerpc,ppc64,ppc64el,s390x,sparc64
 mesa-libgallium deb libs optional arch=linux-any
 mesa-opencl-icd deb libs optional arch=amd64,arm64,armel,armhf,i386,loong64,mips64el,powerpc,ppc64,ppc64el,riscv64,s390x,sparc64,x32
 mesa-teflon-delegate deb libs optional arch=arm64
 mesa-va-drivers deb libs optional arch=linux-any profile=!pkg.mesa.nolibva profile:v1=!pkg.mesa.nolibva
 mesa-vdpau-drivers deb libs optional arch=linux-any
 mesa-vulkan-drivers deb libs optional arch=amd64,arm64,armel,armhf,i386,loong64,mips64el,powerpc,ppc64,ppc64el,riscv64,s390x,sparc64,x32
Checksums-Sha1:
 7f98eca4670fe20cebb327a0d78f01d76332f861 46849080 mesa_25.0.7.orig.tar.xz
 92f64958f5332c57f7f248755706b7a483c4567e 488 mesa_25.0.7.orig.tar.xz.asc
 13cef7c45f92afe7b1b06f603df04461e3e5dbc8 112628 mesa_25.0.7-2+deb13u1.debian.tar.xz
Checksums-Sha256:
 592272df3cf01e85e7db300c449df5061092574d099da275d19e97ef0510f8a6 46849080 mesa_25.0.7.orig.tar.xz
 e997b2207447a4a92167941696c1ff2818161a8ad9df373ec0f1e5407a308df0 488 mesa_25.0.7.orig.tar.xz.asc
 7ea51db6f4c6a39d28269975b7f652e37333a283819557c5901cbd3eccee446a 112628 mesa_25.0.7-2+deb13u1.debian.tar.xz
Files:
 dcbdee66fa6ab4b8a6081aca4a0c3e0d 46849080 mesa_25.0.7.orig.tar.xz
 97aa8112aab450f31c6bc709a1b76f65 488 mesa_25.0.7.orig.tar.xz.asc
 a47c464df85b23e1a60c5166a61675f0 112628 mesa_25.0.7-2+deb13u1.debian.tar.xz

-----BEGIN PGP SIGNATURE-----

iQIzBAEBCgAdFiEE/d0M/zhkJ3YwohhskWT6HRe9XTYFAmo+RJ0ACgkQkWT6HRe9
XTYOIw/+Jtt90gcqyQjOr8vJiXfMzlUKCaDZY/6Q9uplLPRGYxxUiJyj10TkjuNa
81EmJiPYXJvm3J6LFUsnh5oKlXDjhuDq2TR5srm724+sjC5d+23bvF6ZWbeFy6dE
gJEBlLQkL28IhMzTSjL7Vxow0RCALdkCcj66BGffwFuHsdZyAIJBXrgowKLbKPLX
hNOEWURUTJMscXEXgobMgpCuip9gRWuW9n3C+KmhaI/1otKTKxMPWdYSHIIo7giz
9fSWGqIbhZ0wpFa995jeCS9lVwAqhVTouuYveu84hxN/7IFhKDovfbDnlB4TY6MR
b4XocvWHmFtrKaO1JFhAvt/YQp46LytJ/o7mu64EF3C6tvcVuzio5rVupKg34I07
Btvtstrs7i9FnJXdtvH7nsKNVnfu9HF/1jgs2chNNhVIxqPZcRnl1qRN7p8WjLV9
8dPehqEFs6Nmef/az4QkCQoPb/N7xdPsNQeCqZPq99mRwAZLq9NAr4CJ0WvLuOY3
hfKOf0Q30GmuQBCfJHAfn1YenCYdFJByPjiFBuZXpNB+qEZNIvFwKf5ebNnjC+T2
VxgkbHcAXDcOQ53Zea3Uvg4rlJcxUy6qYRGxB9ItQthT/lLsZQZnHkbPaDq/0EfW
OHLwT2gTUYZhdmN5rTCD1WN/2XYJeP+Bga36anmaBRLsx9ErQ1U=
=/MU3
-----END PGP SIGNATURE-----
