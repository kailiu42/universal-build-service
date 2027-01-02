%global systemctl_bin /usr/bin/systemctl
Name:           openldap
Version:        2.6.5
Release:        7
Summary:        LDAP support libraries
License:        OLDAP-2.8
URL:            https://www.openldap.org/
Source0:        https://www.openldap.org/software/download/OpenLDAP/openldap-release/openldap-%{version}.tgz
Source1:        slapd.service
Source2:        slapd.tmpfiles
Source3:        slapd.ldif
Source4:        ldap.conf
Source10:        ltb-project-openldap-ppolicy-check-password-1.1.tar.gz
Source50:        libexec-functions
Source52:        libexec-check-config.sh
Source53:        libexec-upgrade-db.sh
Patch0:         backport-openldap-manpages.patch
Patch1:         backport-openldap-reentrant-gethostby.patch
Patch2:         backport-openldap-smbk5pwd-overlay.patch
Patch3:         backport-openldap-ai-addrconfig.patch
Patch4:         backport-openldap-allop-overlay.patch
Patch5:         backport-openldap-switch-to-lt_dlopenadvise-to-get-RTLD_GLOBAL-set.patch
Patch7:         backport-check-password-makefile.patch
Patch8:         backport-check-password.patch
Patch9:         add-ber_sockbuf_io_udp-to-liber.map.patch
Patch10:        backport-ITS-10193-Asyncmeta-starts-more-than-one-timeout-loo.patch
Patch11:        backport-ITS-10204-slapo-constraint-fix-double-free-on-invali.patch
Patch12:        backport-ITS-10211-slapd-Fix-peercred-uid-and-gid-format.patch
Patch13:        backport-ITS-9037-mdb_page_search-fix-error-code-when-DBI-rec.patch
Patch14:        backport-ITS-10264-free-NoD-data-we-stored-locally.patch
Patch15:        backport-ITS-8047-fix-tls-connection-timeout-handling.patch
Patch16:        backport-openldap-fix-CVE-2026-22185.patch
BuildRequires:  cyrus-sasl-devel openssl-devel krb5-devel unixODBC-devel
BuildRequires:  glibc-devel libtool libtool-ltdl-devel groff perl-interpreter perl-devel perl-generators perl-ExtUtils-Embed
%description
%package        devel
Summary:        LDAP development libraries and header files
Requires:       openldap = %{version}-%{release} cyrus-sasl-devel
%description    devel
%package        servers
Summary:        LDAP server
License:        OLDAP-2.8
Requires:       openldap = %{version}-%{release}
Requires(pre):  shadow-utils
%{?systemd_requires}
BuildRequires:  systemd
BuildRequires:  cracklib-devel
Provides:       ldif2ldbm
%description servers
%package        clients
Summary:        LDAP client utilities
Requires:       openldap = %{version}-%{release}
%description clients
%package_help
%prep
