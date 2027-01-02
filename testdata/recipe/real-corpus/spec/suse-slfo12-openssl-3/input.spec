%define ssletcdir %{_sysconfdir}/ssl
%define sover 3
%define _rname openssl
%define man_suffix 3ssl
%bcond_with lto
%if %{without lto}
%define _lto_cflags %{nil}
%endif
%if 0%{?suse_version} >= 1550 || 0%{?sle_version} >= 150400
%global sle_needs_crypto_policies 1
%endif
%if 0%{?suse_version} > 1600
%global openssl_test_flags HARNESS_JOBS=${RPM_BUILD_NCPUS}
%endif
%define livepatchable 1
Name:           openssl-3
Version:        3.5.0
Release:        0
Summary:        Secure Sockets and Transport Layer Security
License:        Apache-2.0
URL:            https://www.openssl.org/
Source:         https://www.%{_rname}.org/source/%{_rname}-%{version}.tar.gz
Source1:        https://www.%{_rname}.org/source/%{_rname}-%{version}.tar.gz.asc
Source2:        %{_rname}.keyring
Source3:        %{name}.changes
Source4:        baselibs.conf
Source5:        showciphers.c
Source6:        openssl-TESTS-Disable-default-provider-crypto-policies.patch
Patch1:         openssl-no-html-docs.patch
Patch2:         openssl-truststore.patch
Patch3:         openssl-pkgconfig.patch
Patch4:         openssl-ppc64-config.patch
Patch5:         openssl-no-date.patch
Patch6:         openssl-Add-support-for-PROFILE-SYSTEM-system-default-cipher.patch
Patch7:         openssl-Add-FIPS_mode-compatibility-macro.patch
Patch8:         openssl-Add-Kernel-FIPS-mode-flag-support.patch
Patch115:       openssl-CVE-2026-88823-tests.patch
Patch116:       openssl-CVE-2026-35190.patch
Patch117:      openssl-CVE-2026-124709.patch
Patch118:       openssl-3-jitter-seed-honor-config-in-non-FIPS-mode.patch
%ifarch x86_64 || ppc64le
%if 0%{?sle_version} >= 150400 || 0%{?suse_version} >= 1540
BuildRequires:  ulp-macros
%endif
%endif
BuildRequires:  pkgconfig
BuildRequires:  pkgconfig(zlib)
Requires:       libopenssl3 = %{version}-%{release}
Requires:       openssl
Provides:       ssl
Obsoletes:      openssl-1_0_0
Obsoletes:      openssl-1_1_0
%{?suse_build_hwcaps_libs}
%if 0%{?sle_needs_crypto_policies}
Requires:       crypto-policies
%endif
BuildRequires:  jitterentropy-devel >= 3.4.0
%description
%package -n libopenssl3
Summary:        Secure Sockets and Transport Layer Security
Recommends:     ca-certificates-mozilla
Conflicts:      %{name} < %{version}-%{release}
Obsoletes:      libopenssl1_1_0
%if 0%{?sle_needs_crypto_policies}
Requires:       crypto-policies
%endif
Provides:       libopenssl3-hmac = %{version}-%{release}
Obsoletes:      libopenssl3-hmac < %{version}-%{release}
Obsoletes:      libopenssl1_1_0-hmac
Obsoletes:      libopenssl-1_0_0-hmac
%description -n libopenssl3
%package -n libopenssl-3-devel
Summary:        Development files for OpenSSL
Requires:       jitterentropy-devel >= 3.4.0
Requires:       libopenssl3 = %{version}
Requires:       pkgconfig(zlib)
Recommends:     %{name} = %{version}
Provides:       ssl-devel
Conflicts:      ssl-devel
Obsoletes:      libopenssl-1_1_0-devel
Obsoletes:      libopenssl-1_0_0-devel
%description -n libopenssl-3-devel
%package -n libopenssl-3-fips-provider
Summary:        OpenSSL FIPS provider
Requires:       libjitterentropy3 >= 3.4.0
Requires:       libopenssl3 >= %{version}
BuildRequires:  fipscheck
BuildRequires:  jitterentropy-devel >= 3.4.0
%description -n libopenssl-3-fips-provider
%package doc
Summary:        Manpages and additional documentation for openssl
Conflicts:      libopenssl-3-devel < %{version}-%{release}
Conflicts:      openssl-doc
Provides:       openssl-doc = %{version}
Obsoletes:      openssl-doc < %{version}
BuildArch:      noarch
%description doc
%prep
