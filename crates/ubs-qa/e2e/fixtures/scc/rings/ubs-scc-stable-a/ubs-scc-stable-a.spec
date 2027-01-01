Name:           ubs-scc-stable-a
Version:        1
Release:        1
Summary:        Source-controlled producer in the UBS QA stable RPM ring
License:        MIT
BuildArch:      noarch
Source0:        payload.txt
BuildRequires:  coreutils
BuildRequires:  ubs-scc-stable-c

%description
This package reads the installed peer payload but emits only its own source
payload, giving the ring a fixed point.

%install
printf 'scc-input ubs-scc-stable-c: '
cat "%{_datadir}/ubs-scc-stable-c/payload"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
install -m 0644 "%{SOURCE0}" "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
