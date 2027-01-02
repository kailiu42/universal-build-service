%if "@BUILD_FLAVOR@" == "kmp"
	%define main_package 0
	%define kmp_package 1
	%if 0%{?suse_version} >= 1699
		%define kmp_longterm 1
	%endif
	%define name_suffix kmp
	%define dash -
	%define package_summary Kernel modules for VirtualBox
	%if %{undefined kernel_module_directory}
		%define kernel_module_directory /lib/modules
	%endif
%else
	%define main_package 1
	%define kmp_package 0
	%define package_summary VirtualBox is an Emulator
	%define qt5ver %(rpm -q --queryformat %%{version} libQt5Core5|perl -ne '/(\\d+)\\.(\\d+)\\.(\\d+)?/&&printf "%%d%%02d%%02d\\n",$1,$2,$3')
	%if !%{defined _fillupdir}
		%define _fillupdir %{_localstatedir}/adm/fillup-templates
	%endif
	%if ! %{defined _distconfdir}
		%define _distconfdir %{_sysconfdir}
	%endif
	%global __provides_exclude ^libE?GL.so.1.*$
	%define _vbox_instdir %{_prefix}/lib/virtualbox
	%define _udevrulesdir %{_prefix}/lib/udev/rules.d
%endif
%if 0%{?suse_version} >= 1600 && 0%{?suse_version} < 1699
	%global mypython %nil
%else
	%global mypython %nil
%endif
%if "%mypython" != ""
	%global __mypython %{expand:%%__%{mypython}}
	%global mypython_sitelib %{expand:%%%{mypython}_sitelib}
%endif
Name:           virtualbox%{?dash}%{?name_suffix}
Version:        7.2.22
Release:        0
Summary:        %{package_summary}
License:        GPL-3.0-only
%if %{kmp_package}
Group:          System/Kernel
%else
Group:          System/Emulators/PC
%endif
URL:            https://www.virtualbox.org/
Source0:        VirtualBox-%{version}-patched.tpxz
Source1:        UserManual.pdf
Source3:        virtualbox-60-vboxguest.rules
Source4:        virtualbox-default.virtualbox
Source7:        virtualbox-kmp-preamble
Source8:        update-extpack.sh
Source9:        virtualbox-wrapper.sh
Source10:       virtualbox-LocalConfig.kmk
Source11:       virtualbox-60-vboxdrv.rules
Source12:       vboxclient.service
Source13:       vboxservice.service
Source14:       vboxdrv.service
Source15:       vboxadd-service.service
Source16:       vboxconfig.sh
Source17:       vboxguestconfig.sh
Source18:       fix_usb_rules.sh
Source19:       vboxdrv.sh
Source20:       README.autostart
Source21:       vboxweb-service.service
Source22:       vboxweb-service.sh
Source23:       vboxautostart-service.service
Source24:       vboxautostart-service.sh
Source25:       vboxclient.desktop
Source97:       README.build
Source98:       virtualbox-rpmlintrc
Source99:       virtualbox-patch-source.sh
Patch1:         vbox-vboxdrv-init-script.diff
Patch2:         vbox-vboxadd-init-script.diff
Patch3:         fixes_for_gcc13.patch
Patch4:         remove_vbox_video_build.patch
Patch5:         fix_sdl_build.patch
Patch6:         vbox-permissions_warning.diff
Patch7:         vbox-suid-warning.diff
Patch8:         turn_off_cloud_net.patch
Patch9:         vbox-usb-warning.diff
Patch10:        fix_for_leap15.5.patch
Patch12:        host-source.patch
Patch20:        gentoo-C23.patch
Patch30:        kernel-longterm_6-18-44.patch
Patch32:        Leap-16.1.patch
BuildRequires:  %{kernel_module_package_buildreqs}
%if 0%{?kmp_longterm}
BuildRequires:  kernel-syms-longterm
%endif
BuildRequires:  acpica
BuildRequires:  cmake-full
BuildRequires:  dwarves
%if 0%{?suse_version} && 0%{?suse_version} >= 1600
BuildRequires:  gcc
BuildRequires:  gcc-c++
%else
BuildRequires:  gcc12
BuildRequires:  gcc12-c++
%endif
BuildRequires:  kbuild >= 0.1.9998+svn3686
BuildRequires:  libcap-devel
BuildRequires:  libcurl-devel
BuildRequires:  libopenssl-devel
BuildRequires:  libxslt-devel
BuildRequires:  module-init-tools
BuildRequires:  nasm
BuildRequires:  pam-devel
BuildRequires:  yasm
BuildRequires:  zlib-devel
ExclusiveArch:  x86_64
%if 0%{?sle_version} != 120300
Source2:        VirtualBox.appdata.xml
%endif
%if %{main_package}
BuildRequires:  dmidecode
BuildRequires:  e2fsprogs-devel
BuildRequires:  fdupes
BuildRequires:  glibc-devel-static
BuildRequires:  glslang-devel >= 11.5
BuildRequires:  java-devel >= 1.6.0
BuildRequires:  libzio-devel
BuildRequires:  lzfse
BuildRequires:  lzfse-devel
%if "%mypython" != ""
BuildRequires:  %{mypython}-devel
BuildRequires:  %{mypython}-pip
BuildRequires:  %{mypython}-setuptools
BuildRequires:  python-rpm-macros
%endif
BuildRequires:  qt6-tools-linguist
BuildRequires:  rpm
BuildRequires:  sed
BuildRequires:  systemd-rpm-macros
BuildRequires:  sysuser-tools
BuildRequires:  update-desktop-files
BuildRequires:  which
BuildRequires:  xorg-x11-server
BuildRequires:  pkgconfig(Qt6Core) >= 6.8
BuildRequires:  pkgconfig(Qt6DBus)
BuildRequires:  pkgconfig(Qt6Gui)
BuildRequires:  pkgconfig(Qt6Help)
BuildRequires:  pkgconfig(Qt6Network)
BuildRequires:  pkgconfig(Qt6PrintSupport)
BuildRequires:  pkgconfig(Qt6Sql)
BuildRequires:  pkgconfig(Qt6StateMachine)
BuildRequires:  pkgconfig(Qt6Widgets)
BuildRequires:  pkgconfig(Qt6Xml)
BuildRequires:  pkgconfig(alsa)
BuildRequires:  pkgconfig(devmapper)
BuildRequires:  pkgconfig(fontsproto)
BuildRequires:  pkgconfig(glu)
BuildRequires:  pkgconfig(glx)
BuildRequires:  pkgconfig(gsoap) >= 2.8.50
BuildRequires:  pkgconfig(libelf)
BuildRequires:  pkgconfig(libpng)
BuildRequires:  pkgconfig(libpulse)
BuildRequires:  pkgconfig(libssl)
BuildRequires:  pkgconfig(libtpms)
BuildRequires:  pkgconfig(libvncserver)
BuildRequires:  pkgconfig(libxslt)
BuildRequires:  pkgconfig(opus)
BuildRequires:  pkgconfig(randrproto)
BuildRequires:  pkgconfig(renderproto)
BuildRequires:  pkgconfig(resourceproto)
BuildRequires:  pkgconfig(scrnsaverproto)
BuildRequires:  pkgconfig(sdl)
BuildRequires:  pkgconfig(sdl2)
BuildRequires:  pkgconfig(udev)
BuildRequires:  pkgconfig(vpx)
BuildRequires:  pkgconfig(x11)
BuildRequires:  pkgconfig(xau)
BuildRequires:  pkgconfig(xcomposite)
BuildRequires:  pkgconfig(xcursor)
BuildRequires:  pkgconfig(xdmcp)
BuildRequires:  pkgconfig(xext)
BuildRequires:  pkgconfig(xextproto)
BuildRequires:  pkgconfig(xf86driproto)
BuildRequires:  pkgconfig(xfixes)
BuildRequires:  pkgconfig(xinerama)
BuildRequires:  pkgconfig(xineramaproto)
BuildRequires:  pkgconfig(xmu)
BuildRequires:  pkgconfig(xproto)
BuildRequires:  pkgconfig(xrandr)
Requires:       %{name}-kmp = %{version}
Requires(pre):  %fillup_prereq
Requires(post): %_bindir/grep
Requires(post): permissions
Requires(verify): permissions
Conflicts:      %{name}-qt < %{version}
Conflicts:      %{name}-qt > %{version}
Conflicts:      %{name}-websrv < %{version}
Conflicts:      %{name}-websrv > %{version}
Recommends:     %{name}-gui = %{version}
Provides:       %{name}-ose = %{version}
Obsoletes:      %{name}-ose < %{version}
%{?systemd_ordering}
%{?sysusers_requires}
BuildRequires:  libboost_headers-devel
%ifarch amd64 x86_64 ia32e em64t
%if 0%{?suse_version} && 0%{?suse_version} >= 1600
BuildRequires:  gcc-32bit
BuildRequires:  gcc-c++-32bit
%else
BuildRequires:  gcc12-32bit
BuildRequires:  gcc12-c++-32bit
%endif
BuildRequires:  xorg-x11-libX11-devel-32bit
BuildRequires:  xorg-x11-libXext-devel-32bit
BuildRequires:  xorg-x11-libXmu-devel-32bit
BuildRequires:  xorg-x11-libXt-devel-32bit
%endif
%endif
%if %{kmp_package}
BuildRequires:  alsa-devel
BuildRequires:  libiptc-devel
BuildRequires:  libpulse-devel
BuildRequires:  libxml2-devel
Requires:       ca-certificates
Requires:       openSUSE-signkey-cert
%kernel_module_package -p %{SOURCE7} -n virtualbox -x kdump um xen pae xenpae pv
%endif
%if %{main_package}
%description
%package qt
Summary:        Qt GUI part for %{name}
Group:          System/Emulators/PC
Requires(pre):  %{name} = %{version}
Requires:       %{name} = %{version}
Requires(post): permissions
Requires(verify): permissions
Provides:       %{name}-gui = %{version}
Provides:       %{name}-ose:%{_vbox_instdir}/VirtualBox.so
Provides:       %{name}-ose-qt = %{version}
Obsoletes:      %{name}-ose-qt < %{version}
%description qt
%package websrv
Summary:        WebService GUI part for %{name}
Group:          System/Emulators/PC
Requires:       %{name} = %{version}
Provides:       %{name}-gui = %{version}
Obsoletes:      %{name}-vboxwebsrv < %{version}
%description websrv
%package guest-tools
Summary:        VirtualBox guest tools
Group:          System/Emulators/PC
Requires:       %{name}-kmp = %{version}
Requires:       libnotify-tools
Requires:       which
Supplements:    modalias(pci:v000080EEd0000CAFEsv*sd*bc*sc*i*)
Provides:       %{name}-ose-guest-tools = %{version}
Obsoletes:      %{name}-ose-guest-tools < %{version}
Obsoletes:      virtualbox-guest-x11 < %{version}
Obsoletes:      xorg-x11-driver-virtualbox-ose < %{version}
%{?sysusers_requires}
%description guest-tools
%if "%mypython" != ""
%package -n %{mypython}-%{name}
Summary:        Python bindings for %{name}
Group:          Development/Libraries/Python
Requires:       %{name} = %{version}
Provides:       %{mypython}-%{name} = %{version}-%{release}
Obsoletes:      python-%{name} < %{version}-%{release}
Obsoletes:      python2-%{name} < %{version}-%{release}
Obsoletes:      python3-%{name} < %{version}-%{release}
Provides:       %{mypython}-%{name}-ose = %{version}
Obsoletes:      python-%{name}-ose < %{version}
Obsoletes:      python2-%{name}-ose < %{version}
Obsoletes:      python3-%{name}-ose < %{version}
%description -n %{mypython}-%{name}
%endif
%package devel
Summary:        Devel files for %{name}
Group:          Development/Libraries/Other
Requires:       %{name} = %{version}
%if "%mypython" != ""
Requires:       %{mypython}-%{name} = %{version}
%endif
Provides:       %{name}-ose-devel = %{version}
Obsoletes:      %{name}-ose-devel < %{version}
%description devel
%package host-source
Summary:        Source files for %{name} host kernel modules
Group:          Development/Sources
Requires:       %{name} = %{version}
Requires:       gcc
Requires:       kernel-devel
Requires:       libelf-devel
Requires:       make
BuildArch:      noarch
%description host-source
%package guest-source
Summary:        Source files for %{name} guest kernel modules
Group:          Development/Sources
Requires:       gcc
Requires:       kernel-devel
Requires:       libelf-devel
Requires:       make
BuildArch:      noarch
%description guest-source
%package guest-desktop-icons
Summary:        Icons for guest desktop files
Group:          System/Emulators/PC
Requires:       %{name} = %{version}
Recommends:     %{name}-gui = %{version}
BuildArch:      noarch
%description guest-desktop-icons
%package vnc
Summary:        VNC desktop sharing
Group:          System/Emulators/PC
Requires(post): %_bindir/tar
Requires:       %{name} = %{version}
%description vnc
%endif
%if %{kmp_package}
%description
%endif
%prep
