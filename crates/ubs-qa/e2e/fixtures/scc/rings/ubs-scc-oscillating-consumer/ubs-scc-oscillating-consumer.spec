Name:           ubs-scc-oscillating-consumer
Version:        1
Release:        1
Summary:        External observer of the UBS QA oscillating RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-oscillating-a >= 1

%description
This package records the actual A payload installed in its build root. The
version constraint excludes the bootstrap RPM even on a seeded cold start.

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
