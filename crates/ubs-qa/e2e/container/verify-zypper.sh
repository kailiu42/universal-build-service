#!/bin/sh
set -eu
if [ -f /input/ca.crt ]; then
    cp /input/ca.crt /etc/pki/trust/anchors/ubs-e2e.crt
    update-ca-certificates
fi
rpm --import /input/pubkey.asc
url=$(cat /input/repository.url)
zypper --non-interactive addrepo --check --gpgcheck "$url" ubs-e2e
zypper --non-interactive --gpg-auto-import-keys refresh ubs-e2e
zypper --non-interactive install ubs-e2e-hello
test "$(ubs-e2e-hello)" = "Hello from UBS 2.0"
