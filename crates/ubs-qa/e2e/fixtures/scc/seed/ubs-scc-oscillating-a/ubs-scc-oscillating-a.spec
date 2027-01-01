Name:           ubs-scc-oscillating-a
Version:        0.1
Release:        1
Summary:        Bootstrap producer for the UBS QA oscillating RPM ring
License:        MIT
BuildArch:      noarch
BuildRequires:  coreutils

%description
The bootstrap producer has no ring dependency and can be built independently.

%install
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
printf 'bootstrap-oscillating\n' > "$root/payload"
chmod 0644 "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
