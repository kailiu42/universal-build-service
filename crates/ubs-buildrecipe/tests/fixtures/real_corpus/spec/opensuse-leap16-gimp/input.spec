%if %{undefined requires_eq}
%define requires_eq() %(echo '%*' | LC_ALL=C xargs -r rpm -q --qf 'Requires: %%{name} = %%{epoch}:%%{version}\\n' | sed -e 's/ (none):/ /' -e 's/ 0:/ /' | grep -v "is not")
%endif
%define requires_file() %( readlink -f '%*' | LC_ALL=C xargs -r rpm -q --qf 'Requires: %%{name} >= %%{epoch}:%%{version}\\n' -f | sed -e 's/ (none):/ /' -e 's/ 0:/ /' | grep -v "is not")
%if 0%{?suse_version} >= 1550
%bcond_without libheif
%else
%bcond_with    libheif
%endif
%if 0%{?sle_version} && 0%{?sle_version} < 160000
%bcond_with    libjpegxl
%else
%bcond_without libjpegxl
%endif
%bcond_with debug_in_build_gimp
%define alsa_version            1.0.0
%define appstream_version       0.16.1
%define atk_version             2.4.0
%define babl_version            0.1.114
%define cairo_version           1.14.0
%define cairo_pdf_version       1.14.0
%define dbus_glib_version       0.70
%define gdk_pixbuf_version      2.30.8
%define fontconfig_version      2.12.4
%define freetype2_version       2.1.7
%define exiv2_version           0.27.4
%define gdk_pixbuf_version      2.30.8
%define gegl_version            0.4.62
%define gexiv2_version          0.14.0
%define glib_version            2.70.0
%define gtk3_version            3.24.50
%define gudev_version           167
%define harfbuzz_version        2.8.2
%define lcms2_version           2.8
%define libexif_version         0.6.15
%define libheif_version         1.15.1
%define liblzma_version         5.0.0
%define libmypaint_version      1.4.0
%define libopenjp2_version      2.1.0
%define libpng_version          1.6.25
%define librsvg_version         2.40.6
%define libunwind_version       1.1.0
%define libwebp_version         0.6.0
%define mypaint_brushes_version 1.3.0
%define OpenEXR_version         1.6.1
%define pango_version           1.55.0
%define poppler_data_version    0.4.9
%define poppler_glib_version    0.69.0
%define vapigen_version         0.40.0
%define libvala_version         0.40.0
%define libtiff_version         4.0.0
%define libjxl_version          0.7.0
%define json_glib_version       1.2.6
%global lua_lgi lua53-lgi
%global abiver 5
%global apiver 3.0
%bcond_without python_plugin
%define pkg_name gimp
Name:           gimp
Version:        3.0.8
Release:        0
%global pkg_version %{version}
Summary:        The GNU Image Manipulation Program
License:        GPL-3.0-or-later
Group:          Productivity/Graphics/Bitmap Editors
URL:            https://www.gimp.org/
Source:         https://download.gimp.org/pub/gimp/v3.0/%{pkg_name}-%{pkg_version}.tar.xz
Source1:        macros.gimp
Source2:        openSUSE.gpl
Patch1:         gimp-2.99.19-cm-system-monitor-profile-by-default.patch
Patch2:         gimp-2.99.19-external-help-browser.patch
Patch3:         gimp-2.99.19-no-phone-home-default.patch
Patch4:         gimp-CVE-2026-2239.patch
Patch5:         gimp-CVE-2026-4150.patch
Patch6:         gimp-CVE-2026-4153.patch
Patch7:         gimp-CVE-2026-4154.patch
Patch8:         gimp-CVE-2026-4151.patch
Patch35:        gimp-CVE-2026-82324.patch
Patch36:        gimp-CVE-2026-82328.patch
Patch37:        gimp-CVE-2026-82343.patch
Patch38:        gimp-CVE-2026-119528.patch
%if %{with debug_in_build_gimp}
BuildRequires:  gdb
%endif
%if %{with python_plugin}
BuildRequires:  python3 >= 3.6.0
BuildRequires:  python3-gobject
%endif
BuildRequires:  AppStream
BuildRequires:  python3-gi-docgen
BuildRequires:  meson
BuildRequires:  cmake
BuildRequires:  aalib-devel
BuildRequires:  flex
BuildRequires:  bison
BuildRequires:  fdupes
BuildRequires:  gcc-c++
BuildRequires:  gegl >= %{gegl_version}
BuildRequires:  ghostscript-devel
BuildRequires:  ghostscript-library
BuildRequires:  glib-networking
BuildRequires:  gtk-doc
BuildRequires:  intltool >= 0.40.1
BuildRequires:  libwmf-devel >= 0.2.8
%if %{with gimp_lua}
BuildRequires:  %{lua_lgi}
%endif
BuildRequires:  pkgconfig
%if 0%{?suse_version}
BuildRequires:  gdk-pixbuf-loader-rsvg
BuildRequires:  libxslt-tools
BuildRequires:  update-desktop-files
%endif
%if 0%{?suse_version} >= 1600
BuildRequires:  /usr/bin/gtk-update-icon-cache
%endif
BuildRequires:  qoi-devel
BuildRequires:  xdg-utils
BuildRequires:  libbacktrace-devel
BuildRequires:  pkgconfig(bash-completion)
BuildRequires:  pkgconfig(cfitsio)
BuildRequires:  pkgconfig(libjxl) >= %{libjxl_version}
BuildRequires:  pkgconfig(OpenEXR) >= %{OpenEXR_version}
BuildRequires:  pkgconfig(alsa) >= %{alsa_version}
BuildRequires:  pkgconfig(appstream) >= %{appstream_version}
BuildRequires:  pkgconfig(atk) >= %{atk_version}
BuildRequires:  pkgconfig(babl-0.1) >= %{babl_version}
BuildRequires:  pkgconfig(bzip2)
BuildRequires:  pkgconfig(cairo) >= %{cairo_version}
BuildRequires:  pkgconfig(cairo-pdf) >= %{cairo_pdf_version}
BuildRequires:  pkgconfig(dbus-glib-1) >= %{dbus_glib_version}
BuildRequires:  pkgconfig(fontconfig) >= %{fontconfig_version}
BuildRequires:  pkgconfig(freetype2) >= %{freetype2_version}
BuildRequires:  pkgconfig(gdk-pixbuf-2.0) >= %{gdk_pixbuf_version}
BuildRequires:  pkgconfig(gegl-0.4) >= %{gegl_version}
BuildRequires:  pkgconfig(gexiv2) >= %{gexiv2_version}
BuildRequires:  pkgconfig(gjs-1.0)
BuildRequires:  pkgconfig(glib-2.0) >= %{glib_version}
BuildRequires:  pkgconfig(gobject-introspection-1.0)
BuildRequires:  pkgconfig(gtk+-3.0) >= %{gtk3_version}
BuildRequires:  pkgconfig(gudev-1.0) >= %{gudev_version}
BuildRequires:  pkgconfig(harfbuzz) >= %{harfbuzz_version}
BuildRequires:  pkgconfig(iso-codes)
BuildRequires:  pkgconfig(json-glib-1.0) >= %{json_glib_version}
BuildRequires:  pkgconfig(lcms2) >= %{lcms2_version}
BuildRequires:  pkgconfig(libarchive)
BuildRequires:  pkgconfig(libexif) >= %{libexif_version}
%if %{with libheif}
BuildRequires:  pkgconfig(libheif) >= %{libheif_version}
BuildRequires:  libheif-aom >= %{libheif_version}
%endif
BuildRequires:  pkgconfig(libjpeg)
BuildRequires:  pkgconfig(liblzma) >= %{liblzma_version}
BuildRequires:  pkgconfig(libmng)
BuildRequires:  pkgconfig(libmypaint) >= %{libmypaint_version}
BuildRequires:  pkgconfig(libopenjp2) >= %{libopenjp2_version}
BuildRequires:  pkgconfig(libpng) >= %{libpng_version}
BuildRequires:  pkgconfig(librsvg-2.0) >= %{librsvg_version}
BuildRequires:  pkgconfig(libtiff-4) >= %{libtiff_version}
BuildRequires:  pkgconfig(libunwind) >= %{libunwind_version}
BuildRequires:  pkgconfig(libwebp) >= %{libwebp_version}
BuildRequires:  pkgconfig(mypaint-brushes-1.0) >= %{mypaint_brushes_version}
BuildRequires:  pkgconfig(pango) >= %{pango_version}
BuildRequires:  pkgconfig(poppler-data) >= %{poppler_data_version}
BuildRequires:  pkgconfig(poppler-glib) >= %{poppler_glib_version}
BuildRequires:  pkgconfig(shared-mime-info)
BuildRequires:  pkgconfig(vapigen) >= %{vapigen_version}
BuildRequires:  pkgconfig(x11)
BuildRequires:  pkgconfig(xcursor)
BuildRequires:  pkgconfig(xext)
BuildRequires:  pkgconfig(xfixes)
BuildRequires:  pkgconfig(xmu)
BuildRequires:  pkgconfig(xpm)
BuildRequires:  pkgconfig(zlib)
BuildRequires:  python3 >= 3.6.0
BuildRequires:  python3-gobject
BuildRequires:  typelib-1_0-Babl-0_1 >= %{babl_version}
BuildRequires:  typelib-1_0-Gegl-0_4 >= %{gegl_version}
BuildRequires:  typelib-1_0-GExiv2-0_10 >= %{gexiv2_version}
%requires_eq    gegl-0_4
Requires:       gjs
Requires:       libgimp-3_0-0 = %{version}
Requires:       libgimpui-3_0-0 = %{version}
%if %{with libheif}
Requires:       libheif-aom >= %{libheif_version}
%endif
%if %{with gimp_lua}
Requires:       %{lua_lgi}
%endif
Requires:       shared-mime-info
Requires:       xdg-utils
Requires:       typelib-1_0-Babl-0_1 >= %{babl_version}
Requires:       typelib-1_0-Gegl-0_4 >= %{gegl_version}
Requires:       typelib-1_0-GExiv2-0_10 >= %{gexiv2_version}
Recommends:     %{name}-plugins-python3 = %{version}
Recommends:     iso-codes
Suggests:       AdobeICCProfiles
Obsoletes:      %{name}-help-browser
Provides:       gimp-3.0 = %{version}
Provides:       gimp(abi) = %{abiver}
Provides:       gimp(api) = %{apiver}
%if "%{name}" != "%{pkg_name}"
Conflicts:      gimp
%endif
%description
%package -n libgimp-3_0-0
Summary:        The GNU Image Manipulation Program - Libraries
Group:          System/Libraries
%requires_file %{_libdir}/libbabl-0.1.so
%requires_file %{_libdir}/libgegl-0.4.so
%requires_file %{_libdir}/libgexiv2.so
%description -n libgimp-3_0-0
%package -n libgimpui-3_0-0
Summary:        The GNU Image Manipulation Program - UI Libraries
Group:          System/Libraries
%description -n libgimpui-3_0-0
%if %{with python_plugin}
%package plugin-python3
Summary:        The GNU Image Manipulation Program - python3 goject introspection plugins
Group:          Productivity/Graphics/Bitmap Editors
Requires:       %{name} = %{version}
Requires:       python3 >= 3.6.0
Requires:       python3-gobject
Provides:       gimp-3.0-plugin-python3 = %{version}-%{release}
Supplements:    %{name}
Provides:       gimp-plugins-python3 = %{version}-%{release}
Obsoletes:      gimp-plugins-python3 < %{version}-%{release}
%description plugin-python3
%endif
%package vala
Summary:        The GNU Image Manipulation Program - Vala development files
Group:          Productivity/Graphics/Bitmap Editors
Requires:       %{name}-devel = %{version}
Provides:       gimp-3.0-vala = %{version}-%{release}
%description vala
%package plugin-aa
Summary:        The GNU Image Manipulation Program -- ASCII-Art output plugin
Group:          Productivity/Graphics/Bitmap Editors
Requires:       %{name} = %{version}
Supplements:    (%{name} and libaa1)
Provides:       gimp-3.0-plugin-aa = %{version}-%{release}
%description plugin-aa
%package devel
Summary:        The GNU Image Manipulation Program
Group:          Development/Libraries/Other
Requires:       libgimp-3_0-0 = %{version}
Requires:       libgimpui-3_0-0 = %{version}
Provides:       gimp-3.0-devel = %{version}
Provides:       gimp-doc = 2.6.4
Obsoletes:      gimp-doc < 2.6.4
Obsoletes:      gimp-unstable-devel < 2.6.0
%description devel
%package extension-goat-excercises
Summary:        The GNU Image Manipulation Program
Group:          Development/Libraries/Other
Requires:       libgimpui-3_0-0 = %{version}
Requires:       gimp-3.0-vala = %{version}
Requires:       gimp-3.0-devel = %{version}
Requires:       gimp-3.0-plugin-python3 = %{version}
%description extension-goat-excercises
%lang_package
%prep
