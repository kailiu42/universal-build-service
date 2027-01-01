Name:           ubs-scc-stable-consumer
Version:        1
Release:        1
Summary:        External observer of the UBS QA stable RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils
BuildRequires:  ubs-scc-stable-a >= 1

%description
This package records the actual A payload installed in its build root. The
version constraint excludes the bootstrap RPM even on a seeded cold start.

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
