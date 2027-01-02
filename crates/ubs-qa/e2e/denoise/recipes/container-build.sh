#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
export SOURCE_DATE_EPOCH=1767225600 TZ=UTC LC_ALL=C
action=$1 format=$2 variant=$3
name=ubs-denoise-probe

sign_arch() {
    export GNUPGHOME
    GNUPGHOME=$(mktemp -d)
    signer='UBS Denoise QA <ubs@example.invalid>'
    gpg --batch --pinentry-mode loopback --passphrase '' --quick-generate-key "$signer" ed25519 sign 0
    for package in "$1"/*.pkg.tar.zst; do
        gpg --batch --local-user "$signer" --detach-sign "$package"
    done
}

if [ "$action" = sign ]; then
    cp /input/*.pkg.tar.zst /out/
    sign_arch /out
    exit
fi

case "$format" in
    rpm) zypper --non-interactive install --no-recommends rpm-build gcc make ;;
    deb)
        apt-get update
        DEBIAN_FRONTEND=noninteractive apt-get -y install --no-install-recommends build-essential
        mkdir /build
        ;;
    arch)
        pacman -Syu --noconfirm --needed base-devel
        useradd -m -s /bin/bash builder
        ;;
    apk)
        apk add --no-progress abuild build-base
        adduser -D builder
        addgroup builder abuild
        mkdir -p /home/builder/packages /home/builder/keys /tree
        chown -R builder:builder /home/builder
        su -s /bin/sh builder -c '
            export HOME=/home/builder ABUILD_USERDIR=/home/builder/keys ABUILD_USERCONF=/dev/null
            export PACKAGER="UBS QA <ubs@example.invalid>"
            abuild-keygen -n -q
            set -- "$ABUILD_USERDIR"/*.rsa
            test "$#" = 1 && test -f "$1"
            mv "$1" "$ABUILD_USERDIR/signing.rsa"
            mv "$1.pub" "$ABUILD_USERDIR/signing.rsa.pub"
        '
        cp /home/builder/keys/signing.rsa.pub /etc/apk/keys/
        ;;
esac

build_one() {
    input=$1 dest=$2 variation=$3
    mkdir -p "$dest" /work
    cp -Rp "$input/." /work/
    cd /work
    case "$format" in
    rpm)
        rpmbuild -bb "$name.spec" --define '_sourcedir /work' --define '_topdir /root/rpmbuild' \
            --define 'use_source_date_epoch_as_buildtime 1' --define 'clamp_mtime_to_source_date_epoch 1'
        find /root/rpmbuild/RPMS -type f -name '*.rpm' -exec cp -- {} "$dest/" \;
        rm -r /root/rpmbuild
        ;;
    deb)
        version=$(dpkg-parsechangelog -SVersion)
        mv /work "/build/$name-$version"
        cd "/build/$name-$version"
        dpkg-buildpackage -b -us -uc
        cp /build/*.deb "$dest/"
        cd /
        rm -r /build/*
        ;;
    arch)
        chown -R builder /work
        runuser -u builder -- makepkg --noconfirm --cleanbuild
        cp ./*.pkg.tar.zst "$dest/"
        if [ "$variation" = signed ]; then sign_arch "$dest"; fi
        ;;
    apk)
        mv /work "/tree/$name"
        chown -R builder:builder "/tree/$name"
        cd "/tree/$name"
        su -s /bin/sh builder -c '
            export HOME=/home/builder ABUILD_USERDIR=/home/builder/keys ABUILD_USERCONF=/dev/null
            export PACKAGER="UBS QA <ubs@example.invalid>"
            export PACKAGER_PRIVKEY="$ABUILD_USERDIR/signing.rsa" REPODEST="$HOME/packages"
            abuild
        '
        find /home/builder/packages -type f -name '*.apk' -exec cp -- {} "$dest/" \;
        cd /
        rm -rf "/tree/$name" /home/builder/packages/*
        ;;
    esac
    cd /
    rm -rf /work
    test -n "$(find "$dest" -type f -print -quit)"
}

if [ "$action" = build-many ]; then
    for source in /input/*; do
        variation=${source##*/}
        build_one "$source" "/out/$variation" "$variation"
    done
else
    build_one /input /out "$variant"
fi
