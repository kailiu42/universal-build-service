Name:           ubs-scc-oscillating-c
Version:        1
Release:        1
Summary:        Second relay in the UBS QA oscillating RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-oscillating-b

%description
This package carries B's build-time nonce back to A.

%install
peer="%{_datadir}/ubs-scc-oscillating-b/payload"
printf 'scc-input ubs-scc-oscillating-b: '
cat "$peer"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
install -m 0644 "$peer" "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
