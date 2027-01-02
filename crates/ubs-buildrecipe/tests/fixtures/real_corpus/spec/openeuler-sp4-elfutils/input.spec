Name: elfutils
Version: 0.190
Release: 14
Summary: A collection of utilities and DSOs to handle ELF files and DWARF data
URL: https://elfutils.org/
License: GPL-3.0-or-later AND (GPL-2.0-or-later OR LGPL-3.0-or-later)
Source: https://sourceware.org/elfutils/ftp/%{version}/elfutils-%{version}.tar.bz2
Patch0: Fix-segfault-in-eu-ar-m.patch
Patch1: Fix-issue-of-moving-files-by-ar-or-br.patch
Patch2: CVE-2024-25260.patch
Patch3: Backport-fix-handling-of-corefiles-with-non-contiguous-segments.patch
Patch4: add-sw_64-support.patch
Patch5: backport-fix-riscv64-return-value-location-retrieval-implementation.patch
Patch6000: backport-CVE-2025-1352.patch
Patch6001: backport-CVE-2025-1365.patch
Patch6002: backport-CVE-2025-1371.patch
Patch6003: backport-CVE-2025-1372.patch
Patch6004: backport-CVE-2025-1376.patch
Patch6005: backport-CVE-2025-1377.patch
Patch6006: backport-libelf-fix-OOB-read-in-elf_getarsym-32-bit-archive-index-count.patch
Patch6007: backport-libelf-Bounds-check-archive-symbol-index-count-on-the-mmap-path.patch
Patch6008: backport-libelf-Correct-the-size-of-the-in-memory-datastructure-off-by-one.patch
Patch6009: backport-tests-Add-ar-header-only-test-to-ar-getarsym-mem.patch
Patch6010: backport-fix-build-against-upcoming-gcc-14.patch
Requires: elfutils-libelf = %{version}-%{release}
Requires: elfutils-libs = %{version}-%{release}
Requires: glibc >= 2.7 libstdc++
Recommends: elfutils-extra
BuildRequires: gcc >= 4.1.2-33 m4 automake zlib-devel gdb-headless gcc-c++
BuildRequires: bzip2-devel xz-devel xz-libs zstd-devel
BuildRequires: pkgconfig(libmicrohttpd) >= 0.9.33
BuildRequires: pkgconfig(libcurl) >= 7.29.0
BuildRequires: pkgconfig(sqlite3) >= 3.7.17
BuildRequires: pkgconfig(libarchive) >= 3.1.2
%define _gnu %{nil}
%define _programprefix eu-
%description
%package extra
Summary: extra package including debug tools
Provides: elfutils-extra
Requires: elfutils = %{version}-%{release}
%description extra
%package libs
Summary: Libraries to handle compiled objects
License: GPL-2.0-or-later OR LGPL-3.0-or-later
Requires: elfutils-libelf = %{version}-%{release}
Requires: default-yama-scope
%description libs
%package devel
Summary: Development libraries to handle compiled objects.
License: GPL-2.0-or-later OR LGPL-3.0-or-later
Provides:  elfutils-libelf-devel-static elfutils-devel-static
Obsoletes: elfutils-libelf-devel-static < %{version}-%{release} elfutils-devel-static < %{version}-%{release}
Requires: elfutils-libs = %{version}-%{release}
Requires: elfutils-libelf-devel = %{version}-%{release}
%description devel
%package libelf
Summary: Library to read and write ELF files
License: GPL-2.0-or-later OR LGPL-3.0-or-later
%description libelf
%package libelf-devel
Summary: Development support for libelf
License: GPL-2.0-or-later OR LGPL-3.0-or-later
Requires: elfutils-libelf = %{version}-%{release}
Conflicts: libelf-devel
%description libelf-devel
%package default-yama-scope
Summary: Default yama attach scope sysctl setting
License: GPL-2.0-or-later OR LGPL-3.0-or-later
Provides: default-yama-scope
BuildArch: noarch
%description default-yama-scope
%package help
Summary: Help documents for elfutils
Buildarch: noarch
%description help
%package debuginfod-client
Summary: Library and command line client for build-id HTTP ELF/DWARF server
License: GPL-3.0-or-later AND (GPL-2.0-or-later OR LGPL-3.0-or-later)
%package debuginfod-client-devel
Summary: Libraries and headers to build debuginfod client applications
Requires: %{name}-debuginfod-client = %{version}-%{release}
License: GPL-2.0-or-later OR LGPL-3.0-or-later
%package debuginfod
Summary: HTTP ELF/DWARF file server addressed by build-id
License: GPL-3.0-or-later
BuildRequires: systemd
Requires(post):   systemd
Requires(preun):  systemd
Requires(postun): systemd
Requires(pre): shadow-utils
Requires: bsdtar
%description debuginfod-client
%description debuginfod-client-devel
%description debuginfod
%prep
