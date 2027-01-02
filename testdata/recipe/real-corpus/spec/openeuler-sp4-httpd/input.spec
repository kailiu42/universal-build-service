%define contentdir %{_datadir}/httpd
%define docroot /var/www
%define suexec_caller apache
%define mmn 20120211
%define mmnisa %{mmn}%{__isa_name}%{__isa_bits}
%global mpm event
Name:             httpd
Summary:          Apache HTTP Server
Version:          2.4.58
Release:          30
License:          ASL 2.0
URL:              https://httpd.apache.org/
Source0:          https://archive.apache.org/dist/httpd/httpd-%{version}.tar.bz2
Source1:          index.html
Source2:          httpd.logrotate
Source3:          instance.conf
Source4:          httpd-ssl-pass-dialog
Source5:          httpd.tmpfiles
Source6:          httpd.service
Source7:          action-graceful.sh
Source8:          action-configtest.sh
Source9:          server-status.conf
Source10:         httpd.conf
Source11:         00-base.conf
Source12:         00-mpm.conf
Source13:         00-lua.conf
Source14:         01-cgi.conf
Source15:         00-dav.conf
Source16:         00-proxy.conf
Source17:         00-ssl.conf
Source18:         01-ldap.conf
Source19:         00-proxyhtml.conf
Source20:         userdir.conf
Source21:         ssl.conf
Source22:         welcome.conf
Source23:         manual.conf
Source24:         00-systemd.conf
Source25:         01-session.conf
Source26:         10-listen443.conf
Source27:         httpd.socket
Source28:         00-optional.conf
Source29:         01-md.conf
Source30:         README.confd
Source31:         README.confmod
Source32:         httpd.service.xml
Source40:         htcacheclean.service
Source41:         htcacheclean.sysconf
Source42:         httpd-init.service
Source43:         httpd-ssl-gencerts
Source44:         httpd@.service
Patch0:           backport-httpd-2.4.1-apctl.patch
Patch1:           backport-httpd-2.4.9-apxs.patch
Patch2:           backport-httpd-2.4.1-deplibs.patch
Patch3:           backport-httpd-2.4.3-apctl-systemd.patch
Patch4:           backport-httpd-2.4.53-detect-systemd.patch
Patch5:           backport-httpd-2.4.53-export.patch
Patch6:           backport-httpd-2.4.43-corelimit.patch
Patch7:           backport-httpd-2.4.25-selinux.patch
Patch6030:        backport-CVE-2026-135118.patch
Patch6031:        backport-CVE-2026-136280.patch
Patch6032:        backport-CVE-2026-121991.patch
Patch6033:        backport-CVE-2026-140065.patch
BuildRequires:    gcc autoconf pkgconfig findutils xmlto perl-interpreter perl-generators systemd-devel
BuildRequires:    zlib-devel libselinux-devel lua-devel brotli-devel
BuildRequires:    apr-devel >= 1.5.0 apr-util-devel >= 1.5.0 pcre2-devel
Requires:         mailcap system-logos-httpd mod_http2
Requires:         httpd-tools = %{version}-%{release} httpd-filesystem = %{version}-%{release}
Requires(pre):    httpd-filesystem
Requires(preun):  systemd-units
Requires(postun): systemd-units
Requires(post):   systemd-units
Provides:         mod_proxy_uwsgi = %{version}-%{release}
Provides:         webserver httpd-mmn = %{mmn} httpd-mmn = %{mmnisa}
Provides:         mod_dav = %{version}-%{release} httpd-suexec = %{version}-%{release}
Obsoletes:        mod_proxy_uwsgi < 2.0.17.1-2 httpd-suexec
Conflicts:        apr < 1.5.0-1
%description
%package devel
Summary: Development files for %{name}
Requires: apr-devel apr-util-devel pkgconfig httpd = %{version}-%{release}
%description devel
%package help
Summary: Documents and man pages for HTTP Server
Requires: httpd = %{version}-%{release}
BuildArch: noarch
%description help
%package filesystem
Summary: The basic directory for HTTP Server
BuildArch: noarch
Requires(pre): shadow-utils
%description filesystem
%package tools
Summary: Related tools for use HTTP Server
%description tools
%package -n mod_ssl
Summary: SSL and TLS modules for HTTP Server
Epoch: 1
BuildRequires: openssl-devel
Requires(pre): httpd-filesystem
Requires: httpd = 0:%{version}-%{release} httpd-mmn = %{mmnisa} sscg >= 2.2.0
Conflicts: openssl-libs < 1:1.0.1h-4
%description -n mod_ssl
%package -n mod_md
Summary: Certificate provisioning using ACME for HTTP Server
Requires: httpd = 0:%{version}-%{release} httpd-mmn = %{mmnisa}
BuildRequires: jansson-devel libcurl-devel
%description -n mod_md
%package -n mod_proxy_html
Summary: HTML content filters for the HTTP Server
Requires: httpd = 0:%{version}-%{release} httpd-mmn = %{mmnisa}
BuildRequires: libxml2-devel
Epoch: 1
Obsoletes: mod_proxy_html < 1:2.4.1-2
%description -n mod_proxy_html
%package -n mod_ldap
Summary: LDAP authentication module for Apache HTTP Server
Requires: httpd = 0:%{version}-%{release} httpd-mmn = %{mmnisa}
Requires: apr-util-ldap
%description -n mod_ldap
%package -n mod_session
Summary: Session support for Apache HTTP Server
Requires: httpd = 0:%{version}-%{release} httpd-mmn = %{mmnisa}
%description -n mod_session
%prep
