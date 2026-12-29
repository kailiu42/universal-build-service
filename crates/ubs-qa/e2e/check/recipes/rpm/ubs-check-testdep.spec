Name:           ubs-check-testdep
Version:        1.0
Release:        1
Summary:        UBS check probe build dependency
License:        MIT
BuildArch:      noarch

%description
A build dependency selected by the check probe's default RPM conditional.

%install
mkdir -p %{buildroot}%{_bindir}
cat > %{buildroot}%{_bindir}/ubs-check-testdep <<'EOF'
#!/bin/sh
echo 'UBS_CHECK_POLICY_RPM_DEP_USED'
EOF
chmod 755 %{buildroot}%{_bindir}/ubs-check-testdep

%files
%{_bindir}/ubs-check-testdep
