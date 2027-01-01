Name:           ubs-scc-oscillating-a
Version:        1
Release:        1
Summary:        Nondeterministic producer in the UBS QA oscillating RPM ring
License:        MIT
BuildArch:      noarch
Source0:        mode.txt
BuildRequires:  coreutils
BuildRequires:  ubs-scc-oscillating-c

%description
In random mode each rebuild emits fresh local entropy, even when the source
and build inputs are identical. Fixed mode establishes a stable generation
before exercising a warm oscillation.

%install
printf 'scc-input ubs-scc-oscillating-c: '
cat "%{_datadir}/ubs-scc-oscillating-c/payload"
root="%{buildroot}%{_datadir}/%{name}"
install -d -m 0755 "$root"
case "$(cat "%{SOURCE0}")" in
  fixed)
    printf 'warm-v1\n' > "$root/payload"
    ;;
  random)
    od -An -v -N32 -tx1 /dev/urandom > nonce.hex
    nonce="$(tr -d '[:space:]' < nonce.hex)"
    test "${#nonce}" -eq 64
    printf 'nonce=%%s\n' "$nonce" > "$root/payload"
    ;;
  *)
    echo 'mode.txt must contain fixed or random' >&2
    exit 1
    ;;
esac
chmod 0644 "$root/payload"
touch -d '@946684800' "$root" "$root/payload"

%files
%{_datadir}/%{name}
