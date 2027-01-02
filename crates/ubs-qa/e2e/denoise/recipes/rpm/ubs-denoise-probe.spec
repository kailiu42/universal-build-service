# SPDX-License-Identifier: Apache-2.0
%global debug_package %{nil}
Name:           ubs-denoise-probe
Version:        @VERSION@
Release:        1
Summary:        UBS native package comparison probe
License:        Apache-2.0
Source0:        Makefile
Source1:        probe.c
Source2:        message.c
Source3:        install-probe
Source4:        probe.txt
BuildRequires:  gcc
BuildRequires:  make

%description
Standalone UBS QA probe.

%if @SPLIT@
%package extra
Summary:        Extra UBS QA payload
%description extra
Optional payload that changes the package inventory.
%endif

%if @DEBUG@
%package debug
Summary:        Separate debugging information for the UBS QA probe
%description debug
Optional detached debugging information for the probe executable.
%endif

%prep
cp %{SOURCE0} %{SOURCE1} %{SOURCE2} %{SOURCE3} %{SOURCE4} .

%build
%make_build CFLAGS="%{optflags} -g"
%if @DEBUG@
objcopy --only-keep-debug ubs-denoise-probe ubs-denoise-probe.debug
%endif

%install
sh ./install-probe "%{buildroot}" @MODE@ @LINK@
%if @SPLIT@
install -Dm644 probe.txt "%{buildroot}%{_datadir}/ubs-denoise-probe/extra.txt"
%endif
%if @DEBUG@
install -Dm644 ubs-denoise-probe.debug "%{buildroot}%{_datadir}/ubs-denoise-probe/ubs-denoise-probe.debug"
%endif

%if @SCRIPT@
%post
printf '%s\n' 'ubs-denoise-probe configured'
%endif

%files
%{_bindir}/ubs-denoise-probe
%{_bindir}/ubs-denoise-alias
%{_datadir}/ubs-denoise-probe/probe.txt
%{_datadir}/ubs-denoise-probe/alternate.txt

%if @SPLIT@
%files extra
%{_datadir}/ubs-denoise-probe/extra.txt
%endif

%if @DEBUG@
%files debug
%{_datadir}/ubs-denoise-probe/ubs-denoise-probe.debug
%endif
