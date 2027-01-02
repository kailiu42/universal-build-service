%define _winelibdir %_libdir
%global         flavor @BUILD_FLAVOR@%{nil}
%define         psuffix %{nil}
%define         wow64 1
%define         staging 0
%if "%{flavor}" == "staging"
%define         psuffix -staging
%define         staging 1
%endif
%define         _lto_cflags %{nil}
Name:           wine%{psuffix}
%define downloadver  10.10
Version:        10.10
Release:        0
Summary:        An MS Windows Emulator
Group:          System/Emulators/PC
License:        LGPL-2.1-or-later
URL:            https://winehq.org
Source0:        https://dl.winehq.org/wine/source/10.x/wine-%{downloadver}.tar.xz
Source1:        https://dl.winehq.org/wine/source/10.x/wine-%{downloadver}.tar.xz.sign
Source2:        https://keyserver.ubuntu.com/pks/lookup?op=get&search=0xda23579a74d4ad9af9d3f945cefac8eaaf17519d#/wine.keyring
%if %{staging}
Source3:        https://github.com/wine-staging/wine-staging/archive/v%{downloadver}.tar.gz#/wine-staging-%{downloadver}.tar.xz
%endif
Source97:       baselibs.conf
Source98:       wine.rpmlintrc
Source99:       get-sources.sh
BuildRequires:  autoconf
BuildRequires:  bison
BuildRequires:  flex
BuildRequires:  giflib-devel
BuildRequires:  libgsm-devel
BuildRequires:  update-desktop-files
BuildRequires:  pkgconfig(OpenCL)
BuildRequires:  pkgconfig(alsa)
BuildRequires:  pkgconfig(dbus-1)
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(freetype2)
BuildRequires:  pkgconfig(gl)
BuildRequires:  pkgconfig(glib-2.0)
BuildRequires:  pkgconfig(glut)
BuildRequires:  pkgconfig(gnutls)
BuildRequires:  pkgconfig(gstreamer-1.0)
BuildRequires:  pkgconfig(gstreamer-plugins-base-1.0)
BuildRequires:  pkgconfig(gtk+-3.0)
BuildRequires:  pkgconfig(krb5)
BuildRequires:  pkgconfig(lcms2)
BuildRequires:  pkgconfig(ldap)
BuildRequires:  pkgconfig(libavcodec)
BuildRequires:  pkgconfig(libgphoto2)
BuildRequires:  pkgconfig(libjpeg)
BuildRequires:  pkgconfig(libmpg123)
BuildRequires:  pkgconfig(libpcap)
BuildRequires:  pkgconfig(libpcsclite)
BuildRequires:  pkgconfig(libpng)
BuildRequires:  pkgconfig(libpulse)
BuildRequires:  pkgconfig(libsystemd)
BuildRequires:  pkgconfig(libtiff-4)
BuildRequires:  pkgconfig(libudev)
BuildRequires:  pkgconfig(libunwind)
BuildRequires:  pkgconfig(libusb-1.0)
BuildRequires:  pkgconfig(libv4l2)
BuildRequires:  pkgconfig(libvkd3d)
BuildRequires:  pkgconfig(libxml-2.0)
BuildRequires:  pkgconfig(libxslt)
BuildRequires:  pkgconfig(ncurses)
BuildRequires:  pkgconfig(odbc)
BuildRequires:  pkgconfig(openal)
BuildRequires:  pkgconfig(openssl)
BuildRequires:  pkgconfig(osmesa)
BuildRequires:  pkgconfig(sane-backends)
BuildRequires:  pkgconfig(sdl2)
BuildRequires:  pkgconfig(smbclient)
BuildRequires:  pkgconfig(vulkan)
BuildRequires:  pkgconfig(wayland-egl)
BuildRequires:  pkgconfig(x11)
BuildRequires:  pkgconfig(xcomposite)
BuildRequires:  pkgconfig(xcursor)
BuildRequires:  pkgconfig(xext)
BuildRequires:  pkgconfig(xfixes)
BuildRequires:  pkgconfig(xi)
BuildRequires:  pkgconfig(xinerama)
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  pkgconfig(xkbregistry)
BuildRequires:  pkgconfig(xrandr)
BuildRequires:  pkgconfig(xrender)
BuildRequires:  pkgconfig(xxf86vm)
BuildRequires:  pkgconfig(zlib)
%ifarch aarch64
BuildRequires:  clang >= 5
BuildRequires:  lld
BuildRequires:  llvm
%endif
%ifarch %{ix86}
BuildRequires:  mingw32-cross-gcc
BuildRequires:  mingw32-filesystem >= 20250221
%endif
%ifarch x86_64
BuildRequires:  mingw64-cross-gcc
BuildRequires:  mingw64-filesystem >= 20250221
%if %{wow64}
BuildRequires:  mingw32-cross-gcc
BuildRequires:  mingw32-filesystem >= 20250221
%endif
%endif
%if 0%{?suse_version} < 1600
BuildRequires:  gcc14-c++
%endif
%if 0%{?suse_version} >= 1600
BuildRequires:  pkgconfig(FAudio)
BuildRequires:  pkgconfig(cups)
BuildRequires:  pkgconfig(libattr)
%else
BuildRequires:  FAudio-devel
BuildRequires:  cups-devel
BuildRequires:  libattr-devel
%endif
%if %{staging}
BuildRequires:  git-core
BuildRequires:  pkgconfig(gtk+-3.0)
BuildRequires:  pkgconfig(libva)
%endif
Requires:       samba-winbind
Recommends:     wine-gecko >= 2.47.4
Recommends:     wine-mono >= 9.4.0
Recommends:     winetricks
Conflicts:      wine
Conflicts:      wine-gecko < 2.47.4
Conflicts:      wine-mono < 9.4.0
Provides:       wine-mp3 = %version
Obsoletes:      wine-mp3 < %version
%if "%{flavor}" != ""
Provides:       wine = %{version}-%{release}
%endif
ExclusiveArch:  aarch64 %{ix86} x86_64
%description
%if %{staging}
%endif
%package devel
Summary:        Files for Wine development
%if "%{flavor}" != ""
Provides:       wine-devel = %{version}
%endif
Conflicts:      wine-devel
%description devel
%prep
