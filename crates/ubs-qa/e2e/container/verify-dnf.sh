#!/bin/sh
set -eu
if [ -f /input/ca.crt ]; then
    cp /input/ca.crt /etc/pki/ca-trust/source/anchors/ubs-e2e.crt
    update-ca-trust
fi
rpm --import /input/pubkey.asc
url=$(cat /input/repository.url)
cat > /etc/yum.repos.d/ubs-e2e.repo <<EOF
[ubs-e2e]
name=UBS e2e
baseurl=$url
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///input/pubkey.asc
EOF
dnf -y install ubs-e2e-hello
test "$(ubs-e2e-hello)" = "Hello from UBS 2.0"
