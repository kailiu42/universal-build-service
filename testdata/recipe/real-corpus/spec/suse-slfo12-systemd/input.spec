%global flavor @BUILD_FLAVOR@%{nil}
%if 0%{?_build_in_place}
%define systemd_version    %{?version_override}%{!?version_override:%(cat meson.version)}
%define systemd_release    %{?release_override}%{!?release_override:0}
%define archive_version    %{nil}
%else
%define systemd_version    257.13
%define systemd_release    0
%define archive_version    +suse.135.g74ced6411d
%endif
%define _testsuitedir %{_systemd_util_dir}/tests
%define xinitconfdir  %{?_distconfdir}%{!?_distconfdir:%{_sysconfdir}}/X11/xinit
%define __when_1() %{expand:%%{?with_%{1}:true}%%{!?with_%{1}:false}}
%define __when_2() %{expand:%%{?with_%{1}:%{2}}%%{!?with_%{1}:false}}
%define when()     %{expand:%%__when_%# %{*}}
%define __when_not_1() %{expand:%%{?with_%{1}:false}%%{!?with_%{1}:true}}
%define __when_not_2() %{expand:%%{?with_%{1}:false}%%{!?with_%{1}:%{2}}}
%define when_not()     %{expand:%%__when_not_%# %{*}}
%define disabled_with()  %{expand:%%{?with_%{1}:disabled}%%{!?with_%{1}:enabled}}
%define enabled_with()   %{expand:%%{?with_%{1}:enabled}%%{!?with_%{1}:disabled}}
%if "%{flavor}" == "mini"
%global mini -mini
%global with_bootstrap 1
%else
%global mini %nil
%bcond_without  apparmor
%bcond_without  docs
%bcond_without  homed
%bcond_without  importd
%bcond_without  journal_remote
%bcond_without  machined
%bcond_without  networkd
%bcond_without  portabled
%bcond_without  resolved
%ifarch %{ix86} x86_64 aarch64
%bcond_without  sd_boot
%else
%bcond_with     sd_boot
%endif
%bcond_without  selinux
%bcond_without  sysvcompat
%bcond_without  testsuite
%endif
%bcond_with upstream
Name:           systemd%{?mini}
URL:            http://www.freedesktop.org/wiki/Software/systemd
Version:        %systemd_version
Release:        %systemd_release
Summary:        A System and Session Manager
License:        LGPL-2.1-or-later
BuildRoot:      %{_tmppath}/%{name}-%{version}-build
%if %{without bootstrap}
BuildRequires:  bpftool
BuildRequires:  clang
%if %{with apparmor}
BuildRequires:  libapparmor-devel
%endif
BuildRequires:  libgcrypt-devel
BuildRequires:  polkit
BuildRequires:  python3-base
%endif
%if %{with docs}
BuildRequires:  docbook-xsl-stylesheets
BuildRequires:  libxslt-tools
BuildRequires:  python3-lxml
%endif
%if %{without bootstrap}
BuildRequires:  pkgconfig(audit)
BuildRequires:  pkgconfig(libbpf)
BuildRequires:  pkgconfig(libdw)
BuildRequires:  pkgconfig(libiptc)
BuildRequires:  pkgconfig(liblz4)
BuildRequires:  pkgconfig(liblzma)
BuildRequires:  pkgconfig(libpcre2-8)
BuildRequires:  pkgconfig(libqrencode)
BuildRequires:  pkgconfig(libseccomp) >= 2.3.1
%if %{with selinux}
BuildRequires:  pkgconfig(libselinux) >= 2.1.9
%endif
BuildRequires:  pkgconfig(libzstd)
%endif
BuildRequires:  fdupes
BuildRequires:  gperf
BuildRequires:  libacl-devel
BuildRequires:  libcap-devel
BuildRequires:  libmount-devel >= 2.27.1
BuildRequires:  meson >= 0.53.2
BuildRequires:  pam-devel
BuildRequires:  python3-Jinja2
BuildRequires:  systemd-rpm-macros
BuildRequires:  sysuser-tools
BuildRequires:  pkgconfig(blkid) >= 2.26
BuildRequires:  acl
BuildRequires:  distribution-release
BuildRequires:  python3-pefile
BuildRequires:  timezone
%if %{with bootstrap}
#!BuildIgnore:  dbus-1
Provides:       systemd = %{version}-%{release}
Conflicts:      systemd
Conflicts:      kiwi
Requires:       this-is-only-for-build-envs
%else
#!BuildIgnore:  udev
Requires:       aaa_base >= 13.2
Requires:       dbus-1 >= 1.4.0
Requires:       kbd
Requires:       netcfg >= 11.5
Requires:       systemd-default-settings-branding
Requires:       systemd-presets-branding
Requires:       util-linux >= 2.27.1
Requires(post): coreutils
Requires(post): findutils
Requires(post): systemd-presets-branding
Requires(post): pam-config >= 0.79-5
Recommends:     libpcre2-8-0
Recommends:     libbpf1
Recommends:     polkit
%endif
OrderWithRequires(post): udev
Suggests:       udev
Provides:       group(systemd-journal)
Conflicts:      filesystem < 11.5
Provides:       sbin_init
Provides:       sysvinit:/sbin/init
Conflicts:      sbin_init
Conflicts:      sysvinit
Obsoletes:      nss-systemd < %{version}-%{release}
Provides:       nss-systemd = %{version}-%{release}
Obsoletes:      nss-myhostname < %{version}-%{release}
Provides:       nss-myhostname = %{version}-%{release}
Provides:       systemd-coredump = %{version}-%{release}
Obsoletes:      systemd-coredump < %{version}-%{release}
Provides:       systemd-logger = %{version}-%{release}
Obsoletes:      systemd-logger < %{version}-%{release}
Provides:       systemd-analyze = %{version}-%{release}
Obsoletes:      pm-utils <= 1.4.1
Obsoletes:      suspend <= 1.0
Obsoletes:      systemd-analyze < 201
Source0:        systemd-%{version}%{archive_version}.tar.xz
Source1:        systemd-rpmlintrc
Source3:        systemd-update-helper
%if %{with sysvcompat}
Source4:        systemd-sysv-install
%endif
Source5:        tmpfiles-suse.conf
Source6:        baselibs.conf
Source7:        triggers.systemd
Source8:        pam.systemd-user
Source9:        pam.systemd-run0
Source14:       kbd-model-map.legacy
Source100:      fixlet-systemd-post.sh
Source200:      files.systemd
Source201:      files.udev
Source202:      files.container
Source203:      files.networkd
Source204:      files.devel
Source205:      files.sysvcompat
Source206:      files.uefi-boot
Source207:      files.experimental
Source208:      files.resolved
Source209:      files.homed
Source210:      files.lang
Source211:      files.journal-remote
Source212:      files.portable
Source213:      files.devel-doc
%if %{without upstream}
Patch:          0001-Drop-support-for-efivar-SystemdOptions.patch
Patch:          0001-Drop-or-soften-some-upstream-warnings.patch
Patch:          0003-udev-restore-some-legacy-symlinks-to-maintain-backwa.patch
%if 0%{?suse_version} > 1600
Patch:          0004-mount-make-sys-kernel-debug.mount-opt-in-rather-than.patch
%endif
Patch:          0005-units-add-After-var.mount-to-fix-PrivateTmp-disconnected-race.patch
%if %{with sysvcompat}
Patch:          0002-rc-local-fix-ordering-startup-for-etc-init.d-boot.lo.patch
Patch:          0008-sysv-generator-translate-Required-Start-into-a-Wants.patch
%endif
Patch:          0009-pid1-handle-console-specificities-weirdness-for-s390.patch
Patch:          1001-journal-again-create-user-journals-for-users-with-hi.patch
Patch:          1002-udev-persistent-net-rules-support.patch
Patch:          5001-Revert-udev-update-devlink-with-the-newer-device-nod.patch
Patch:          5002-Revert-udev-revert-workarounds-for-issues-caused-by-.patch
Patch:          5004-disable-session-freeze.patch
%endif
%description
%package devel
Summary:        Development files for libsystemd and libudev
License:        LGPL-2.1-or-later
Requires:       libsystemd0%{?mini} = %{version}-%{release}
Requires:       libudev%{?mini}1 = %{version}-%{release}
Requires:       systemd-rpm-macros
Provides:       libudev%{?mini}-devel = %{version}-%{release}
Obsoletes:      libudev%{?mini}-devel < %{version}-%{release}
%if %{with bootstrap}
Provides:       systemd-devel = %{version}-%{release}
Conflicts:      systemd-devel
Provides:       libudev-devel = %{version}-%{release}
Conflicts:      libudev-devel
%endif
%description devel
%if %{with sysvcompat}
%package sysvcompat
Summary:        SySV and LSB init script support for systemd (deprecated)
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
Provides:       systemd-sysvinit = %{version}-%{release}
Obsoletes:      systemd-sysvinit < %{version}-%{release}
%description sysvcompat
%endif
%package -n libsystemd0%{?mini}
Summary:        Component library for systemd
License:        LGPL-2.1-or-later
%if %{with bootstrap}
Conflicts:      kiwi
Conflicts:      libsystemd0
Provides:       libsystemd0 = %{version}-%{release}
Requires:       this-is-only-for-build-envs
%endif
%description -n libsystemd0%{?mini}
%package -n udev%{?mini}
Summary:        A rule-based device node and kernel event manager
License:        GPL-2.0-only
URL:            http://www.kernel.org/pub/linux/utils/kernel/hotplug/udev.html
Requires:       %{name} = %{version}-%{release}
%systemd_requires
Requires:       filesystem
%if %{without bootstrap}
Requires:       kmod
Requires:       libkmod2
%endif
Requires:       system-group-hardware
Requires:       group(kvm)
Requires:       group(lp)
Requires(pre):  group(kvm)
Requires(post): sed
Requires(post): coreutils
Requires(postun):coreutils
BuildRequires:  suse-module-tools
%if %{without bootstrap}
BuildRequires:  pkgconfig(fdisk)
BuildRequires:  pkgconfig(libcryptsetup) >= 1.6.0
BuildRequires:  pkgconfig(libkmod) >= 15
BuildRequires:  pkgconfig(libarchive)
BuildRequires:  pkgconfig(libfido2)
BuildRequires:  pkgconfig(tss2-esys)
BuildRequires:  pkgconfig(tss2-mu)
BuildRequires:  pkgconfig(tss2-rc)
Recommends:     libarchive13
Recommends:     libfido2
Recommends:     libtss2-esys0
Recommends:     libtss2-mu0
Recommends:     libtss2-rc0
Recommends:     libtss2-tcti-device0
%endif
Conflicts:      ConsoleKit < 0.4.1
Conflicts:      dracut < 059
Conflicts:      filesystem < 11.5
Conflicts:      util-linux < 2.16
%if %{with bootstrap}
Conflicts:      udev
Provides:       udev = %{version}-%{release}
%endif
%if %{with upstream}
BuildRequires:  pkgconfig(dbus-1)
BuildRequires:  pkgconfig(glib-2.0)
BuildRequires:  pkgconfig(xencontrol)
BuildRequires:  pkgconfig(xkbcommon)
Recommends:     libxkbcommon0
%endif
%description -n udev%{?mini}
%package -n libudev%{?mini}1
Summary:        Dynamic library to access udev device information
License:        LGPL-2.1-or-later
%if %{with bootstrap}
Conflicts:      kiwi
Conflicts:      libudev1
Provides:       libudev1 = %{version}-%{release}
Requires:       this-is-only-for-build-envs
%endif
%description -n libudev%{?mini}1
%if %{with sd_boot}
%package boot
Summary:        A simple UEFI boot manager
License:        LGPL-2.1-or-later
BuildRequires:  pesign-obs-integration
BuildRequires:  python3-pyelftools
%description boot
https://en.opensuse.org/Systemd-boot
%endif
%if %{without bootstrap}
%package container
Summary:        Systemd tools for container management
License:        LGPL-2.1-or-later
%if %{with importd}
BuildRequires:  pkgconfig(bzip2)
BuildRequires:  pkgconfig(libcurl)
BuildRequires:  pkgconfig(zlib)
%endif
Requires:       %{name} = %{version}-%{release}
Requires:       /usr/bin/tar
Requires:       /usr/bin/gpg
%systemd_requires
Obsoletes:      nss-mymachines < %{version}-%{release}
Provides:       nss-mymachines = %{version}-%{release}
Provides:       systemd-container = %{version}-%{release}
Provides:       systemd:%{_bindir}/systemd-nspawn
%if %{with bootstrap}
Conflicts:      systemd-container
Provides:       systemd-container = %{version}-%{release}
%endif
%description container
%endif
%if %{with networkd}
%package networkd
Summary:        Systemd Network Manager
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
%systemd_requires
%sysusers_requires
Obsoletes:      systemd-network < %{version}-%{release}
Provides:       systemd-network = %{version}-%{release}
Provides:       systemd-network:/usr/lib/systemd/systemd-networkd
Suggests:       systemd-resolved
%description networkd
%endif
%if %{with resolved}
%package resolved
Summary:        Systemd Network Name Resolution Manager
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
%systemd_requires
%sysusers_requires
Recommends:     libidn2
BuildRequires:  pkgconfig(libidn2)
BuildRequires:  pkgconfig(openssl)
Obsoletes:      nss-resolve < %{version}-%{release}
Provides:       nss-resolve = %{version}-%{release}
Provides:       systemd-network:/usr/lib/systemd/systemd-resolved
%description resolved
%endif
%if %{with homed}
%package homed
Summary:        Home Area/User Account Manager
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
%systemd_requires
BuildRequires:  pkgconfig(fdisk)
BuildRequires:  pkgconfig(libcryptsetup)
BuildRequires:  pkgconfig(libfido2)
BuildRequires:  pkgconfig(libqrencode)
BuildRequires:  pkgconfig(openssl)
BuildRequires:  pkgconfig(pwquality)
Recommends:     libcryptsetup12
Recommends:     libfido2
Recommends:     libpwquality1
Recommends:     libqrencode4
%description homed
%endif
%if %{with portabled}
%package portable
Summary:        Systemd tools for portable services
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
%systemd_requires
%description portable
http://0pointer.net/blog/walkthrough-for-portable-services.html
https://systemd.io/PORTABLE_SERVICES
%endif
%if %{with journal_remote}
%package journal-remote
Summary:        Gateway for serving journal events over the network using HTTP
License:        LGPL-2.1-or-later
BuildRequires:  pkgconfig(libcurl)
BuildRequires:  pkgconfig(libmicrohttpd) >= 0.9.33
Requires:       %{name} = %{version}-%{release}
%systemd_requires
%description journal-remote
%endif
%if %{with testsuite}
%package testsuite
Summary:        Testsuite for systemd
License:        LGPL-2.1-or-later
Recommends:     python3
Recommends:     python3-colorama
Recommends:     dosfstools
Recommends:     swtpm
Recommends:     tpm2.0-tools
%if %{with resolved}
Recommends:     knot
%endif
%if %{with selinux}
Recommends:     selinux-policy-devel
Recommends:     selinux-policy-targeted
%endif
Requires:       %{name} = %{version}-%{release}
Requires:       attr
Requires:       binutils
Requires:       busybox-static
Requires:       cryptsetup
Requires:       dhcp-client
Requires:       dosfstools
Requires:       iproute2
Requires:       jq
Requires:       libcap-progs
Requires:       lz4
Requires:       make
Requires:       mtools
Requires:       python3-pexpect
Requires:       qemu
Requires:       quota
Requires:       socat
Requires:       squashfs
Requires:       stress-ng
Requires:       systemd-container
Requires:       group(bin)
Requires:       group(daemon)
Requires:       group(games)
Requires:       group(nobody)
Requires:       user(bin)
Requires:       user(daemon)
Requires:       user(games)
Requires:       user(nobody)
Requires:       pkgconfig(libarchive)
Requires:       pkgconfig(libfido2)
Requires:       pkgconfig(libidn2)
Requires:       pkgconfig(libkmod)
Requires:       pkgconfig(libqrencode)
Requires:       pkgconfig(pwquality)
Requires:       pkgconfig(tss2-esys)
Requires:       pkgconfig(tss2-mu)
Requires:       pkgconfig(tss2-rc)
%if %{with sd_boot}
Requires:       systemd-boot
%endif
Requires:       systemd-experimental
%if %{with homed}
Requires:       systemd-homed
%endif
%if %{with journal_remote}
Requires:       systemd-journal-remote
%endif
%if %{with networkd}
Requires:       systemd-networkd
%endif
%if %{with portabled}
Requires:       systemd-portable
%endif
Requires:       xz
%description testsuite
%endif
%package experimental
Summary:        Experimental systemd features
License:        LGPL-2.1-or-later
Requires:       %{name} = %{version}-%{release}
%systemd_requires
%description experimental
%if %{without bootstrap}
%lang_package
%endif
%if %{with docs}
%package doc
Summary:        Additional documentation or doc formats for systemd
License:        LGPL-2.1-or-later
BuildArch:      noarch
%description doc
%endif
%prep
