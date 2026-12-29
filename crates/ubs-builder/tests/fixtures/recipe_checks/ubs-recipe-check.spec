# SPDX-License-Identifier: Apache-2.0
Name: ubs-recipe-check
Version: 1
Release: 1
Summary: Exercise the native RPM check phase
License: MIT
BuildArch: noarch

%description
Local acceptance fixture for the RPM recipe check policy.

%install
install -d %{buildroot}%{_datadir}
echo 'RPM recipe check fixture' > %{buildroot}%{_datadir}/ubs-recipe-check

%check
echo ubs-rpm-recipe-check-ran
exit @CHECK_STATUS@

%files
%{_datadir}/ubs-recipe-check
