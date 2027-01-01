Name:           ubs-scc-stable-c
Version:        1
Release:        1
Summary:        Second relay in the UBS QA stable RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-stable-b

%description
This package carries the exact B payload back to A.

%install
peer="%{_datadir}/ubs-scc-stable-b/payload"
printf 'scc-input ubs-scc-stable-b: '
cat "$peer"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
install -m 0644 "$peer" "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
