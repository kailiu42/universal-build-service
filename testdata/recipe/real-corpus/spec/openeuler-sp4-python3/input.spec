Name: python3
Summary: Interpreter of the Python3 programming language
URL: https://www.python.org/
Version: 3.11.6
Release: 49
License: Python-2.0
%global branchversion 3.11
%global pyshortver 311
%ifarch %{ix86} x86_64 aarch64 riscv64
%bcond_without optimizations
%else
%bcond_with optimizations
%endif
%global pylibdir %{_libdir}/python%{branchversion}
%global dynload_dir %{pylibdir}/lib-dynload
%global LDVERSION_optimized %{branchversion}
%global LDVERSION_debug     %{branchversion}d
%global SOABI_optimized cpython-%{pyshortver}-%{_arch}-linux%{_gnu}
%global SOABI_debug     cpython-%{pyshortver}d-%{_arch}-linux%{_gnu}
%global bytecode_suffixes .cpython-%{pyshortver}*.pyc
%global py_INSTSONAME_optimized libpython%{LDVERSION_optimized}.so.1.0
%global py_INSTSONAME_debug     libpython%{LDVERSION_debug}.so.1.0
%undefine py_auto_byte_compile
%global wordsize 64
BuildRequires: autoconf
BuildRequires: bluez-libs-devel
BuildRequires: bzip2
BuildRequires: bzip2-devel
BuildRequires: desktop-file-utils
BuildRequires: expat-devel
BuildRequires: findutils
BuildRequires: gcc-c++
BuildRequires: gcc
BuildRequires: gdbm-devel
BuildRequires: glibc-all-langpacks
BuildRequires: glibc-devel
BuildRequires: gmp-devel
BuildRequires: libappstream-glib
BuildRequires: libffi-devel
BuildRequires: libnsl2-devel
BuildRequires: libtirpc-devel
BuildRequires: libGL-devel
BuildRequires: libuuid-devel
BuildRequires: libX11-devel
BuildRequires: ncurses-devel
BuildRequires: openssl-devel
BuildRequires: pkgconfig
BuildRequires: readline-devel
BuildRequires: system-rpm-config
BuildRequires: sqlite-devel
BuildRequires: tar
BuildRequires: tcl-devel
BuildRequires: tix-devel
BuildRequires: tk-devel
%ifarch %{valgrind_arches}
BuildRequires: valgrind-devel
%endif
BuildRequires: xz-devel
BuildRequires: zlib-devel
BuildRequires: systemtap-sdt-devel
BuildRequires: net-tools
BuildRequires: python-setuptools-wheel
BuildRequires: python-pip-wheel
Source: https://www.python.org/ftp/python/%{version}/Python-%{version}.tar.xz
Source1: pyconfig.h
Patch1:   00001-rpath.patch
Patch251: 00251-change-user-install-location.patch
Patch6000:  backport-CVE-2024-0397-gh-114572-Fix-locking-in-cert_store_stats-and-g.patch
Patch6001:  backport-CVE-2024-4032-gh-113171-gh-65056-Fix-private-non-global-IP-ad.patch
Patch6002:  backport-fix_xml_tree_assert_error.patch
Patch6003:  backport-CVE-2024-6923-gh-121650-Encode-newlines-in-headers-and-verify-head.patch
Patch6004:  backport-CVE-2024-7592-gh-123067-Fix-quadratic-complexity-in-parsing-quoted.patch
Patch6005:  backport-CVE-2024-8088-gh-123270-Replaced-SanitizedNames-with-a-more-surgic.patch
Patch9000:  add-the-sm3-method-for-obtaining-the-salt-value.patch
Patch9001:  0001-add-loongarch64-support-for-python.patch
Patch9002:  0001-expected_algs-list-to-include-TLS_SM4.patch
Patch9003:  0001-add-sw_64-support.patch
Provides: python%{branchversion} = %{version}-%{release}
Provides: python(abi) = %{branchversion}
Provides: python%{pyshortver} = %{version}-%{release}
Obsoletes: python%{pyshortver}
Requires: python-setuptools-wheel
Requires: python-pip-wheel
Provides: python3-libs
Obsoletes: python3-libs
Provides: python3-enum34 = 1.0.4-5
Obsoletes: python3-enum34 < 1.0.4-5
Obsoletes: python36
Recommends: python3-setuptools
Recommends: python3-pip
%global __requires_exclude ^/usr/bin/python3
%description
%package -n python3-unversioned-command
Summary: The "python" command that runs Python 3
Requires: %{name} = %{version}-%{release}
Provides: python = %{version}-%{release}
Conflicts: python2
%description -n python3-unversioned-command
%package devel
Summary: Libraries and header files needed for Python development
Requires: %{name} = %{version}-%{release}
BuildRequires: python-rpm-macros
Requires: python-rpm-macros
Requires: python3-rpm-macros
Requires: python3-rpm-generators
Requires: python3-setuptools
Provides: %{name}-2to3 = %{version}-%{release}
Provides: 2to3 = %{version}-%{release}
Conflicts: %{name} < %{version}-%{release}
Provides: python3-idle
Obsoletes: python3-idle
Provides: python3-test
Obsoletes: python3-test
Provides: %{name}-tools = %{version}-%{release}
Obsoletes: %{name}-tools < %{version}-%{release}
%description devel
%package tkinter
Summary: A GUI toolkit for Python
Requires: %{name} = %{version}-%{release}
Provides: %{name}-turtle = %{version}-%{release}
Provides: %{name}-tkinter = %{version}-%{release}
%description tkinter
%package debug
Summary: Debug version of the Python runtime
Requires: %{name} = %{version}-%{release}
Requires: %{name}-devel = %{version}-%{release}
Requires: %{name}-tkinter = %{version}-%{release}
%description debug
%package_help
%prep
