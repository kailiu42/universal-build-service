# SPDX-License-Identifier: Apache-2.0
# needssslcertforbuild
Name:           ubs-native-project-certificate
Version:        1
Release:        1
Summary:        UBS native project certificate fixture
License:        GPL-2.0-or-later

%description
Checks that the worker supplies the project certificate in the RPM source directory.

%build
printf '%s  %s\n' '@SHA256@' '%{_sourcedir}/_projectcert.crt' | sha256sum --check --status || exit 1
echo ubs-native-project-certificate-verified

%install
install -D -m 0644 /dev/null %{buildroot}%{_datadir}/ubs-native-project-certificate

%files
%{_datadir}/ubs-native-project-certificate
