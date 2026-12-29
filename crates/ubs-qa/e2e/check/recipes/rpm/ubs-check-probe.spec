%bcond_without tests
Name:           ubs-check-probe
Version:        1.0
Release:        1
Summary:        UBS recipe check acceptance probe
License:        MIT
BuildArch:      noarch
Source0:        ubs-check-probe
Source1:        run-check
%if %{with tests}
BuildRequires:  ubs-check-testdep
%endif

%description
A check-policy probe with an executable payload.

%prep

%build
%if %{with tests}
ubs-check-testdep
%else
echo 'UBS_CHECK_POLICY_RPM_DEP_OMITTED'
%endif

%install
install -Dm755 %{SOURCE0} %{buildroot}%{_bindir}/ubs-check-probe

# BEGIN CHECK
%check
sh %{SOURCE1} %{SOURCE0}
# END CHECK

%files
%{_bindir}/ubs-check-probe
