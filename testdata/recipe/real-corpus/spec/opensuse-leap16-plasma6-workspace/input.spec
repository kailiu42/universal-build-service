%global __qml_requires_opts --qtver 6
%global __requires_exclude qt6qmlimport\\((org\\.kde\\.plasma\\.private|org\\.kde\\.plasma\\.workspace|org\\.kde\\.notificationmanager|org\\.kde\\.plasma\\.lookandfeel|org\\.kde\\.plasma\\.wallpapers|org\\.kde\\.taskmanager|org\\.kde\\.holidayeventshelperplugin|org\\.kde\\.kscreenlocker).*
%define kf6_version 6.14.0
%define qt6_version 6.8.0
%define rname plasma-workspace
%{!?_plasma6_bugfix: %global _plasma6_bugfix %{version}}
%{!?_plasma6_version: %define _plasma6_version %(echo %{_plasma6_bugfix} | awk -F. '{print $1"."$2}')}
%bcond_without released
Name:           plasma6-workspace
Version:        6.4.2
Release:        0
Summary:        The KDE Plasma Workspace Components
License:        GPL-2.0-or-later
URL:            https://www.kde.org/
Source:         https://download.kde.org/stable/plasma/%{version}/%{rname}-%{version}.tar.xz
%if %{with released}
Source1:        https://download.kde.org/stable/plasma/%{version}/%{rname}-%{version}.tar.xz.sig
Source2:        plasma.keyring
%endif
Source3:        sddm.conf
Source4:        waitforkded.conf
Patch501:       0001-Use-qdbus6.patch
Patch502:       0001-Ignore-default-sddm-face-icons.patch
Patch503:       dont-show-yast-modules-in-the-applications-menu.patch
Patch504:       0001-Revert-krunner-Remove-kconf_update-code.patch
Patch506:       0001-Revert-No-icons-on-the-desktop-by-default.patch
BuildRequires:  fdupes
BuildRequires:  kf6-breeze-icons
BuildRequires:  kf6-extra-cmake-modules >= %{kf6_version}
BuildRequires:  kwin6-devel >= %{_plasma6_bugfix}
BuildRequires:  pkgconfig
BuildRequires:  qt6-gui-private-devel >= %{qt6_version}
BuildRequires:  qt6-waylandclient-private-devel >= %{qt6_version}
BuildRequires:  update-desktop-files
BuildRequires:  cmake(AppStreamQt) >= 1.0
BuildRequires:  cmake(Breeze) >= %{_plasma6_bugfix}
BuildRequires:  cmake(KExiv2Qt6)
BuildRequires:  cmake(KF6Archive) >= %{kf6_version}
BuildRequires:  cmake(KF6Auth) >= %{kf6_version}
BuildRequires:  cmake(KF6Baloo) >= %{kf6_version}
BuildRequires:  cmake(KF6CoreAddons) >= %{kf6_version}
BuildRequires:  cmake(KF6Crash) >= %{kf6_version}
BuildRequires:  cmake(KF6DBusAddons) >= %{kf6_version}
BuildRequires:  cmake(KF6Declarative) >= %{kf6_version}
BuildRequires:  cmake(KF6DocTools) >= %{kf6_version}
BuildRequires:  cmake(KF6GlobalAccel) >= %{kf6_version}
BuildRequires:  cmake(KF6GuiAddons) >= %{kf6_version}
BuildRequires:  cmake(KF6Holidays) >= %{kf6_version}
BuildRequires:  cmake(KF6I18n) >= %{kf6_version}
BuildRequires:  cmake(KF6IconThemes) >= %{kf6_version}
BuildRequires:  cmake(KF6IdleTime) >= %{kf6_version}
BuildRequires:  cmake(KF6ItemModels) >= %{kf6_version}
BuildRequires:  cmake(KF6KCMUtils) >= %{kf6_version}
BuildRequires:  cmake(KF6KDED) >= %{kf6_version}
BuildRequires:  cmake(KF6KIO) >= %{kf6_version}
BuildRequires:  cmake(KF6KirigamiPlatform) >= %{kf6_version}
BuildRequires:  cmake(KF6NetworkManagerQt) >= %{kf6_version}
BuildRequires:  cmake(KF6NewStuff) >= %{kf6_version}
BuildRequires:  cmake(KF6Notifications) >= %{kf6_version}
BuildRequires:  cmake(KF6NotifyConfig) >= %{kf6_version}
BuildRequires:  cmake(KF6Package) >= %{kf6_version}
BuildRequires:  cmake(KF6Prison) >= %{kf6_version}
BuildRequires:  cmake(KF6QuickCharts) >= %{kf6_version}
BuildRequires:  cmake(KF6Runner) >= %{kf6_version}
BuildRequires:  cmake(KF6Screen) >= %{_plasma6_bugfix}
BuildRequires:  cmake(KF6Solid) >= %{kf6_version}
BuildRequires:  cmake(KF6StatusNotifierItem) >= %{kf6_version}
BuildRequires:  cmake(KF6Svg) >= %{kf6_version}
BuildRequires:  cmake(KF6TextEditor) >= %{kf6_version}
BuildRequires:  cmake(KF6TextWidgets) >= %{kf6_version}
BuildRequires:  cmake(KF6UnitConversion) >= %{kf6_version}
BuildRequires:  cmake(KF6UserFeedback) >= %{kf6_version}
BuildRequires:  cmake(KF6Wallet) >= %{kf6_version}
BuildRequires:  cmake(KPipeWire) >= %{_plasma6_bugfix}
BuildRequires:  cmake(KScreenLocker) >= %{_plasma6_bugfix}
BuildRequires:  cmake(KSysGuard) >= %{_plasma6_bugfix}
BuildRequires:  cmake(KWayland) >= %{_plasma6_bugfix}
BuildRequires:  cmake(LayerShellQt) >= %{_plasma6_bugfix}
BuildRequires:  cmake(Phonon4Qt6)
BuildRequires:  cmake(Plasma) >= %{_plasma6_bugfix}
BuildRequires:  cmake(Plasma5Support) >= %{_plasma6_bugfix}
BuildRequires:  cmake(PlasmaActivities) >= %{_plasma6_bugfix}
BuildRequires:  cmake(PlasmaActivitiesStats) >= %{_plasma6_bugfix}
BuildRequires:  cmake(PlasmaQuick) >= %{_plasma6_bugfix}
BuildRequires:  cmake(PlasmaWaylandProtocols) >= 1.6
BuildRequires:  cmake(PolkitQt6-1)
BuildRequires:  cmake(QCoro6)
BuildRequires:  cmake(Qt6Concurrent) >= %{qt6_version}
BuildRequires:  cmake(Qt6Core5Compat) >= %{qt6_version}
BuildRequires:  cmake(Qt6DBus) >= %{qt6_version}
BuildRequires:  cmake(Qt6Gui) >= %{qt6_version}
BuildRequires:  cmake(Qt6Location) >= %{qt6_version}
BuildRequires:  cmake(Qt6Network) >= %{qt6_version}
BuildRequires:  cmake(Qt6Positioning) >= %{qt6_version}
BuildRequires:  cmake(Qt6PrintSupport) >= %{qt6_version}
BuildRequires:  cmake(Qt6Qml) >= %{qt6_version}
BuildRequires:  cmake(Qt6Quick) >= %{qt6_version}
BuildRequires:  cmake(Qt6QuickControls2) >= %{qt6_version}
BuildRequires:  cmake(Qt6QuickWidgets) >= %{qt6_version}
BuildRequires:  cmake(Qt6ShaderTools) >= %{qt6_version}
BuildRequires:  cmake(Qt6Sql) >= %{qt6_version}
BuildRequires:  cmake(Qt6Svg) >= %{qt6_version}
BuildRequires:  cmake(Qt6Test) >= %{qt6_version}
BuildRequires:  cmake(Qt6WaylandClient) >= %{qt6_version}
BuildRequires:  cmake(Qt6WaylandCompositor) >= %{qt6_version}
BuildRequires:  cmake(Qt6Widgets) >= %{qt6_version}
BuildRequires:  cmake(ScreenSaverDBusInterface) >= %{_plasma6_bugfix}
BuildRequires:  cmake(packagekitqt6)
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(icu-i18n)
BuildRequires:  pkgconfig(icu-uc)
BuildRequires:  pkgconfig(libcanberra)
BuildRequires:  pkgconfig(libdrm)
BuildRequires:  pkgconfig(libgps)
BuildRequires:  pkgconfig(libpipewire-0.3)
BuildRequires:  pkgconfig(libqalculate) >= 2.0
BuildRequires:  pkgconfig(sm)
BuildRequires:  pkgconfig(wayland-client) >= 1.15
BuildRequires:  pkgconfig(wayland-protocols)
BuildRequires:  pkgconfig(x11)
BuildRequires:  pkgconfig(xcb)
BuildRequires:  pkgconfig(xcb-composite)
BuildRequires:  pkgconfig(xcb-cursor)
BuildRequires:  pkgconfig(xcb-damage)
BuildRequires:  pkgconfig(xcb-image)
BuildRequires:  pkgconfig(xcb-randr)
BuildRequires:  pkgconfig(xcb-shm)
BuildRequires:  pkgconfig(xcb-util)
BuildRequires:  pkgconfig(xcb-xfixes)
BuildRequires:  pkgconfig(xcursor)
BuildRequires:  pkgconfig(xft)
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  pkgconfig(xrender)
BuildRequires:  pkgconfig(xtst)
BuildRequires:  pkgconfig(zlib)
Requires:       iso-codes
Requires:       iso-codes-lang
Requires:       plasma6-workspace-libs = %{version}-%{release}
Requires:       accountsservice
Requires:       breeze6 >= %{_plasma6_bugfix}
Recommends:     drkonqi6 >= %{_plasma6_bugfix}
Requires:       kf6-frameworkintegration-plugin
Requires:       kactivitymanagerd6
Requires:       kde-cli-tools6 >= %{_plasma6_bugfix}
Requires:       kf6-kded
Requires:       kf6-kquickcharts
Requires:       kglobalacceld6 >= %{_plasma6_bugfix}
Requires:       kirigami-addons6 >= 0.10.0
Requires:       kscreen6 >= %{_plasma6_bugfix}
Requires:       kscreenlocker6 >= %{_plasma6_bugfix}
Requires:       kwin6 >= %{_plasma6_bugfix}
Requires:       libkscreen6-plugin >= %{_plasma6_bugfix}
Requires:       qt6-positioning-imports >= %{qt6_version}
Requires:       qt6-tools-qdbus
Requires:       qt6-declarative-imports >= %{qt6_version}
Requires:       kf6-kconfig-imports
Requires:       milou6 >= %{_plasma6_bugfix}
Requires:       qt6-sql-sqlite >= %{qt6_version}
Recommends:     ocean-sound-theme6 >= %{_plasma6_bugfix}
Requires:       kf6-knewstuff-imports >= %{kf6_version}
Requires:       ksystemstats6
Requires:       kf6-kuserfeedback-imports
Requires:       cpp
Requires:       xrdb
Requires:       xsetroot
Requires:       %{_bindir}/grep
Requires:       (sddm-greeter-qt6 if sddm)
Requires:       kio-extras
%requires_ge    libplasma6-components
Recommends:     qt6-virtualkeyboard-imports >= %{qt6_version}
Recommends:     (appmenu-gtk2-module if libgtk-2_0-0)
Recommends:     (appmenu-gtk3-module if libgtk-3-0)
Conflicts:      kdebase4-workspace < 5.3.0
Provides:       plasma5-workspace = %{version}
Obsoletes:      plasma5-workspace < %{version}
Obsoletes:      plasma5-workspace-lang < %{version}
Provides:       gmenudbusmenuproxy = %{version}
Obsoletes:      gmenudbusmenuproxy < %{version}
Conflicts:      unity-gtk-module-common
Provides:       xembedsniproxy = %{version}
Obsoletes:      xembedsniproxy < %{version}
Provides:       xembed-sni-proxy = %{version}
Obsoletes:      xembed-sni-proxy < %{version}
Obsoletes:      khotkeys5 < %{version}
Obsoletes:      khotkeys5-lang < %{version}
Obsoletes:      ksysguard5 < %{version}
Obsoletes:      ksysguard5-lang < %{version}
Conflicts:      kio-extras5 < 15.08.0
Provides:       plasma6-workspace-branding = %{_plasma6_bugfix}
Provides:       plasma6-workspace-branding-upstream = %{version}
Provides:       dbus(org.freedesktop.Notifications)
Provides:       qt6qmlimport(org.kde.plasma.shell)
Provides:       qt6qmlimport(org.kde.plasma.shell.2) = 0
Provides:       qt6qmlimport(org.kde.plasma.shell.panel)
Provides:       qt6qmlimport(org.kde.plasma.shell.panel.0) = 1
Provides:       kde-user-manager = %{version}
Obsoletes:      kde-user-manager < %{version}
%description
%package libs
Summary:        The KDE Plasma Workspace Components
Requires:       plasma6-framework >= %{_plasma6_bugfix}
Provides:       plasma5-workspace-libs = %{version}
Obsoletes:      plasma5-workspace-libs < %{version}
%description libs
%package devel
Summary:        The KDE Plasma Workspace Components
Requires:       plasma6-workspace-libs = %{version}-%{release}
Requires:       cmake(KF6ItemModels) >= %{kf6_version}
Requires:       cmake(LayerShellQt) >= %{_plasma6_bugfix}
Requires:       cmake(Plasma) >= %{_plasma6_bugfix}
Requires:       cmake(Qt6Core) >= %{qt6_version}
Requires:       cmake(Qt6Gui) >= %{qt6_version}
Requires:       cmake(Qt6Quick) >= %{qt6_version}
Conflicts:      kapptemplate <= 16.03.80
Provides:       plasma5-workspace-devel = %{version}
Obsoletes:      plasma5-workspace-devel < %{version}
%description devel
%package -n plasma6-session
Summary:        KDE Plasma 6 Session
Requires:       breeze6 >= %{_plasma6_bugfix}
Requires:       breeze6-decoration >= %{_plasma6_bugfix}
Requires:       kf6-kwindowsystem >= %{kf6_version}
Requires:       plasma6-desktop >= %{_plasma6_bugfix}
Requires:       plasma6-workspace >= %{_plasma6_bugfix}
Requires:       polkit-kde-agent-6 >= %{_plasma6_bugfix}
Requires:       powerdevil6 >= %{_plasma6_bugfix}
Requires:       systemsettings6 >= %{_plasma6_bugfix}
Requires:       (kwayland-integration6 if kwayland)
Requires:       qt6-wayland
Requires:       (libqt5-qtwayland if libQt5Gui5)
Requires:       pipewire
Requires:       xdg-user-dirs
Requires:       xorg-x11-server-wayland
Provides:       kdebase4-session = %{version}
Obsoletes:      kdebase4-session < %{version}
Provides:       plasma5-session = %{version}
Obsoletes:      plasma5-session < %{version}
Provides:       plasma5-session-wayland = %{version}
Obsoletes:      plasma5-session-wayland < %{version}
Recommends:     plasma6-session-x11 = %{version}
BuildArch:      noarch
%description -n plasma6-session
%package -n plasma6-session-x11
Summary:        KDE Plasma 6 Session on X11
Requires:       kwin6-x11 >= %{_plasma6_bugfix}
Requires:       plasma6-session = %{version}
Requires:       xf86-input-libinput
Requires:       xorg-x11-server
Requires(post): update-alternatives
Requires(postun): update-alternatives
%description -n plasma6-session-x11
%package -n sddm-qt6-branding-openSUSE
Summary:        Plasma 6 branding for SDDM
Requires:       plasma6-sddm-theme-openSUSE
Requires:       sddm-greeter-qt6
Supplements:    (%{name} and sddm)
%description -n sddm-qt6-branding-openSUSE
%lang_package
%prep
