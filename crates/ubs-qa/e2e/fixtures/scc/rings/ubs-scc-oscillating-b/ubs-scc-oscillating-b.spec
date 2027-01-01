Name:           ubs-scc-oscillating-b
Version:        1
Release:        1
Summary:        First relay in the UBS QA oscillating RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-oscillating-a

%description
This package carries A's build-time nonce around the ring.

%install
peer="%{_datadir}/ubs-scc-oscillating-a/payload"
printf 'scc-input ubs-scc-oscillating-a: '
cat "$peer"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
install -m 0644 "$peer" "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
