Name:           @PACKAGE@
Version:        1
Release:        0
Summary:        Disposable per-build Pod lifecycle fixture
License:        MIT
%description
A package build held long enough to observe restart or cancellation.

%prep
%setup -q -c -T

%build
echo 'ubs-pod-worker: holding live build'
sleep 150

%install
mkdir -p %{buildroot}%{_datadir}/%{name}
printf 'pod-worker fixture 1\n' > %{buildroot}%{_datadir}/%{name}/built

%files
%{_datadir}/%{name}
