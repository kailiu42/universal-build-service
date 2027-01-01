Name:           ubs-scc-stable-b
Version:        1
Release:        1
Summary:        First relay in the UBS QA stable RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-stable-a

%description
This package carries the exact A payload around the ring.

%install
peer="%{_datadir}/ubs-scc-stable-a/payload"
printf 'scc-input ubs-scc-stable-a: '
cat "$peer"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
install -m 0644 "$peer" "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
