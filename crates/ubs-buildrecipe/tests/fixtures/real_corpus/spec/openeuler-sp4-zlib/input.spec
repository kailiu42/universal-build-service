Name:             zlib
Version:          1.2.13
Release:          7
License:          zlib and Boost
URL:              http://www.zlib.net
Source0:          http://www.zlib.net/zlib-%{version}.tar.xz
BuildRequires:    automake, autoconf, libtool
%description
%package          devel
Requires:         %{name} = %{version}-%{release}

Provides:         zlib-static
Obsoletes:        zlib-static
%package          help
BuildArch:        noarch
%package          -n minizip
Requires:         %{name} = %{version}-%{release}
%package          -n minizip-devel
Requires:         minizip = %{version}-%{release}
Requires:         %{name}-devel = %{version}-%{release}
%files
%files devel
%files help
%files -n minizip
%files -n minizip-devel
