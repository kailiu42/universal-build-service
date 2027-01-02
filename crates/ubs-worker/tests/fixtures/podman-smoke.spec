# SPDX-License-Identifier: Apache-2.0
Name:           podman-smoke
Version:        1
Release:        1
Summary:        UBS rootless Podman RPM smoke fixture
License:        Apache-2.0
BuildArch:      noarch
Source1:        podman-smoke-helper

%description
Exercises process descriptors in the rootless Podman RPM build root.

%prep
test "$(id -u):$(id -g)" = 399:399
test "$(stat -c %u:%g "%{SOURCE1}")" = 399:399
chmod a+rx "%{SOURCE1}"
test -x "%{SOURCE1}"

%build
"%{SOURCE1}"
test "$(readlink /dev/fd)" = /proc/self/fd
test -L /dev/stdin
test -L /dev/stdout
test -L /dev/stderr
/bin/bash -ec 'diff <(printf ok) <(printf ok)'
echo ok > smoke-in
{
    read -r value </dev/stdin
    echo "$value" >/dev/stdout
    echo "$value" >/dev/stderr
} < smoke-in > smoke-out 2> smoke-err
diff smoke-in smoke-out
diff smoke-in smoke-err
echo ubs-podman-smoke-ok

%install
install -D -m 0644 /dev/null %{buildroot}%{_datadir}/podman-smoke

%files
%{_datadir}/podman-smoke
