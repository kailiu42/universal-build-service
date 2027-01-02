%define pgmajor 17
%define pgminor 12
%define pgname postgresql%pgmajor
%define libpq libpq5
%define libecpg libecpg6
%define libpq_so libpq.so.5
%define libecpg_so libecpg.so.6
%define pgbasedir %_prefix/lib/%pgname
%define pgtestdir %pgbasedir/test
%define pgbindir %pgbasedir/bin
%define pglibdir %pgbasedir/%_lib
%define pgincludedir %_includedir/pgsql
%define pgdatadir %_datadir/%pgname
%define pgdocdir %_docdir/%pgname
%define pgextensiondir %pgdatadir/extension
%define pgcontribdir %pgdatadir/contrib
%define pgmandir %_mandir
%if 0%{?prerelease:1}
%define pgversion  %{pgmajor}~%{prerelease}
%define tarversion %{pgmajor}%{prerelease}
%else
%define pgversion %{pgmajor}.%{pgminor}
%define tarversion %{pgversion}
%endif
%if %pgmajor == 19 || ( %pgmajor == 17 && 0%{?sle_version} == 120200 )
%define buildlibs 1
%else
%define buildlibs 0
%endif
%define requires_file() %( readlink -f '%*' | LC_ALL=C xargs -r rpm -q --qf 'Requires: %%{name} >= %%{epoch}:%%{version}\\n' -f | sed -e 's/ (none):/ /' -e 's/ 0:/ /' | grep -v "is not")
%if "@BUILD_FLAVOR@" == "mini"
%define devel devel-mini
%define mini 1
%define buildlibs 1
Name:           %pgname-mini
%else
%define devel devel
%define mini 0
Name:           %pgname
%endif
%define python python3
%if %pgmajor >= 17
%bcond_with derived
%else
%bcond_without derived
%endif
%if 0%{?suse_version} >= 1610
%define         packaging_level 42
%bcond_without alts
Requires:       pg_alts
%else
%define         packaging_level 18
%bcond_with alts
%define install_alternatives /usr/share/postgresql/install-alternatives %pgmajor
%endif
%if %pgmajor >= 18 && 0%{?suse_version} >= 1500
    %bcond_without curl
    %if 0%{?sle_version} >= 150400 || 0%{?suse_version} >= 1600
        %bcond_without uring
    %else
        %bcond_with uring
    %endif
    %bcond_without numa
%else
    %bcond_with curl
    %bcond_with uring
    %bcond_with numa
%endif
%if 0%{?suse_version} >= 1500
%bcond_without liblz4
%endif
%if 0%{?sle_version} >= 150100 || 0%{?suse_version} >= 1550
%bcond_without libzstd
%endif
%if %{without derived}
BuildRequires:  bison
BuildRequires:  docbook-xsl-stylesheets
BuildRequires:  flex
BuildRequires:  perl
%endif
%if %mini
%bcond_with  selinux
%if %pgmajor >= 16
%bcond_without icu
%else
%bcond_with  icu
%endif
%else
BuildRequires:  %{python}-devel
BuildRequires:  docbook_4
BuildRequires:  gettext-devel
BuildRequires:  libuuid-devel
BuildRequires:  ncurses-devel
BuildRequires:  pam-devel
BuildRequires:  readline-devel
BuildRequires:  tcl-devel
BuildRequires:  timezone
BuildRequires:  zlib-devel
%if %{with liblz4}
BuildRequires:  pkgconfig(liblz4)
%endif
%if %{with libzstd}
BuildRequires:  pkgconfig(libzstd)
%endif
%bcond_without  selinux
%bcond_without  icu
%if  !%buildlibs
BuildRequires:  %libecpg
BuildRequires:  %libpq
%endif
%if 0%{?suse_version} >= 1500
%ifarch riscv64 loongarch64
%bcond_with     llvm
%else
%bcond_without  llvm
%endif
%else
%bcond_with     llvm
%endif
%endif
%if 0%{?suse_version} < 1600
%if 0%{?sle_version} < 150600
%define postgresql_llvm_version 15
%else
%define postgresql_llvm_version 17
%endif
%endif
%ifnarch %arm
%bcond_without  check
%else
%bcond_with     check
%endif
BuildRequires:  fdupes
%if %{with icu}
BuildRequires:  libicu-devel
%endif
%if %{with selinux}
BuildRequires:  libselinux-devel
%endif
%if %{with llvm}
BuildRequires:  clang%{?postgresql_llvm_version}
BuildRequires:  gcc-c++
BuildRequires:  llvm%{?postgresql_llvm_version}-devel
%endif
BuildRequires:  libxslt-devel
BuildRequires:  pkg-config
%if 0%{?suse_version} >= 1500
BuildRequires:  openssl-devel
BuildRequires:  (pkgconfig(ldap) or openldap2-devel)
%else
%if 0%{?sle_version} >= 120400
BuildRequires:  libopenssl-1_1-devel
%else
BuildRequires:  openssl-devel
%endif
BuildRequires:  openldap2-devel
%endif
BuildRequires:  pkgconfig(krb5)
BuildRequires:  pkgconfig(libsystemd)
%if %{with curl}
BuildRequires:  pkgconfig(libcurl)
%endif
%if %{with uring}
BuildRequires:  pkgconfig(liburing)
%endif
%if %{with numa}
BuildRequires:  pkgconfig(numa)
%endif
BuildRequires:  postgresql-noarch == %packaging_level
BuildRequires:  pkgconfig(systemd)
#!BuildIgnore:  %pgname
#!BuildIgnore:  %pgname-server
#!BuildIgnore:  %pgname-devel
#!BuildIgnore:  %pgname-server-devel
#!BuildIgnore:  %pgname-llvmjit
#!BuildIgnore:  %pgname-llvmjit-devel
#!BuildIgnore:  %pgname-contrib
#!BuildIgnore:  %pgname-docs
#!BuildIgnore:  %pgname-test
#!BuildIgnore:  %pgname-pltcl
#!BuildIgnore:  %pgname-plperl
#!BuildIgnore:  %pgname-plpython
#!BuildIgnore:  postgresql-implementation
#!BuildIgnore:  postgresql-server-implementation
#!BuildIgnore:  postgresql-server-devel-implementation
#!BuildIgnore:  postgresql-llvmjit-devel-implementation
Summary:        Basic Clients and Utilities for PostgreSQL
License:        PostgreSQL
Group:          Productivity/Databases/Tools
Version:        %pgversion
Release:        0
Source0:        https://ftp.postgresql.org/pub/source/v%{tarversion}/postgresql-%{tarversion}.tar.bz2
Source1:        https://ftp.postgresql.org/pub/source/v%{tarversion}/postgresql-%{tarversion}.tar.bz2.sha256
Source2:        baselibs.conf
Source17:       postgresql-rpmlintrc
Patch1:         postgresql-conf.patch
Patch2:         postresql-pg_config_paths.patch
Patch4:         postgresql-plperl-keep-rpath.patch
Patch8:         postgresql-testsuite-keep-results-file.patch
Patch9:         postgresql-var-run-socket.patch
%if %{with llvm}
Patch10:        postgresql-llvm-optional.patch
Patch11:        0001-jit-Workaround-potential-datalayout-mismatch-on-s390.patch
%endif
URL:            https://www.postgresql.org/
BuildRoot:      %{_tmppath}/%{name}-%{version}-build
Provides:       postgresql = %version-%release
Provides:       postgresql-implementation = %packaging_level
Requires:       %libpq >= %version
Requires(post): postgresql-noarch >= %packaging_level
Requires(postun): postgresql-noarch >= %packaging_level
Conflicts:      postgresql-noarch < 12.0.1
%description
%package -n %libpq
Summary:        Shared Libraries Required for PostgreSQL Clients
Group:          Productivity/Databases/Clients
Provides:       postgresql-libs:%_libdir/libpq.so.5
Obsoletes:      postgresql-libs < %version
%if "%_lib" == "lib64"
Conflicts:      %libpq-32bit < %version
%endif
%ifarch ia64
Conflicts:      %libpq-x86 < %version
%endif
%ifarch ppc64
Obsoletes:      postgresql-libs-64bit
%endif
%description -n %libpq
%package -n %libecpg
Summary:        Shared Libraries Required for PostgreSQL Clients
Group:          Productivity/Databases/Clients
Provides:       postgresql-libs:%_libdir/libecpg.so.6
%description -n %libecpg
%package -n %pgname-%devel
Summary:        PostgreSQL client development header files and libraries
Group:          Development/Libraries/C and C++
Provides:       postgresql-devel = %version-%release
Provides:       postgresql-devel-implementation = %packaging_level
%if %mini
Requires:       this-is-only-for-build-envs
Provides:       %libecpg = %version-%release
Provides:       %libpq = %version-%release
Provides:       %pgname-devel = %version-%release
Conflicts:      %libecpg
Conflicts:      %libpq
Conflicts:      %pgname-devel
%else
Requires:       %libecpg >= %version
Requires:       %libpq >= %version
Requires:       postgresql-devel-noarch >= %packaging_level
%endif
Provides:       postgresql-devel-exclusive = %pgmajor
Conflicts:      postgresql-devel-exclusive < %pgmajor
%package server-devel
Summary:        PostgreSQL server development header files and utilities
Group:          Development/Libraries/C and C++
Provides:       postgresql-server-devel = %version-%release
Provides:       postgresql-server-devel-implementation = %packaging_level
Requires(post): postgresql-server-devel-noarch >= %packaging_level
Requires(postun): postgresql-server-devel-noarch >= %packaging_level
Requires:       %pgname-devel = %version
Requires:       %pgname-server = %version-%release
Provides:       postgresql-server-devel-exclusive = %pgmajor
Conflicts:      postgresql-server-devel-exclusive < %pgmajor
Requires:       libxslt-devel
Requires:       openssl-devel
Requires:       pam-devel
Requires:       readline-devel
Requires:       zlib-devel
Requires:       pkgconfig(krb5)
%if %{with icu}
Requires:       libicu-devel
%endif
%if %{with selinux}
Requires:       libselinux-devel
%endif
%if %{with numa}
Requires:       pkgconfig(numa)
%endif
%if %{with llvm}
Recommends:     %pgname-llvmjit-devel = %version-%release
%endif
%description server-devel
%description -n %pgname-%devel
%package server
Summary:        The Programs Needed to Create and Run a PostgreSQL Server
Group:          Productivity/Databases/Servers
PreReq:         postgresql = %version
Requires:       glibc-locale
Requires:       timezone
%if %{with llvm}
Recommends:     %{name}-llvmjit
%endif
Provides:       postgresql-server-implementation = %packaging_level
Requires:       %libpq >= %version
Requires(pre):  postgresql-server-noarch >= %packaging_level
Requires(preun): postgresql-server-noarch >= %packaging_level
Requires(postun): postgresql-server-noarch >= %packaging_level
Requires(post): postgresql-noarch >= %packaging_level
Requires(postun): postgresql-noarch >= %packaging_level
%description server
%package llvmjit
Summary:        Just-in-time compilation support for PostgreSQL
Group:          Productivity/Databases/Servers
Provides:       postgresql-llvmjit-implementation = %packaging_level
Requires:       %pgname-server = %version-%release
Requires:       postgresql-llvmjit-noarch >= %packaging_level
%description llvmjit
%package llvmjit-devel
Summary:        PostgreSQL development files for extensions with LLVM support
Group:          Development/Libraries/C and C++
Provides:       postgresql-llvmjit-devel = %version-%release
Provides:       postgresql-llvmjit-devel-implementation = %packaging_level
Requires:       %pgname-server-devel = %version
%if %{with llvm}
Requires:       %pgname-llvmjit = %version
Requires(post): postgresql-llvmjit-devel-noarch >= %packaging_level
Requires(postun): postgresql-llvmjit-devel-noarch >= %packaging_level
%if %{with alts}
Requires:       %_bindir/clang
Requires:       %_bindir/llc
%else
Requires:       clang%{?postgresql_llvm_version}
Requires:       llvm%{?postgresql_llvm_version}
%endif
%endif
%description llvmjit-devel
%package test
Summary:        The test suite for PostgreSQL
Group:          Productivity/Databases/Servers
Provides:       postgresql-test-implementation = %packaging_level
Requires:       %pgname-server = %version
Requires:       postgresql-test-noarch >= %packaging_level
%description test
%package docs
Summary:        HTML Documentation for PostgreSQL
Group:          Productivity/Databases/Tools
Provides:       postgresql-docs-implementation = %packaging_level
Requires:       postgresql-docs-noarch >= %packaging_level
BuildArch:      noarch
%description docs
%package contrib
Summary:        Contributed Extensions and Additions to PostgreSQL
Group:          Productivity/Databases/Tools
Provides:       postgresql-contrib-implementation = %packaging_level
Requires:       postgresql-contrib-noarch >= %packaging_level
Requires(post): %pgname >= %{version}
Requires:       %pgname >= %{version}
PreReq:         %pgname-server = %version-%release
%description contrib
%package plperl
Summary:        The PL/Tcl, PL/Perl, and  PL/Python procedural languages for PostgreSQL
Group:          Productivity/Databases/Servers
Provides:       postgresql-plperl-implementation = %packaging_level
Requires:       %pgname-server = %version-%release
Requires:       perl = %perl_version
Requires:       postgresql-plperl-noarch >= %packaging_level
%description plperl
%package plpython
Summary:        The PL/Python Procedural Languages for PostgreSQL
Group:          Productivity/Databases/Servers
Provides:       postgresql-plpython-implementation = %packaging_level
Requires:       %pgname-server = %version-%release
Requires:       %python
Requires:       postgresql-plpython-noarch >= %packaging_level
%description plpython
%package pltcl
Summary:        PL/Tcl Procedural Language for PostgreSQL
Group:          Productivity/Databases/Tools
Provides:       postgresql-pltcl-implementation = %packaging_level
Requires:       %pgname-server = %version
Requires:       postgresql-pltcl-noarch >= %packaging_level
Requires:       tcl
%description pltcl
%prep
