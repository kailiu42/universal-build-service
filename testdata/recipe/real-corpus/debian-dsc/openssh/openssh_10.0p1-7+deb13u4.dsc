-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA512

Format: 3.0 (quilt)
Source: openssh
Binary: openssh-client, openssh-client-gssapi, openssh-server, openssh-server-gssapi, openssh-sftp-server, openssh-tests, ssh, ssh-askpass-gnome, openssh-client-udeb, openssh-server-udeb
Architecture: any all
Version: 1:10.0p1-7+deb13u4
Maintainer: Debian OpenSSH Maintainers <debian-ssh@lists.debian.org>
Uploaders: Colin Watson <cjwatson@debian.org>, Matthew Vernon <matthew@debian.org>
Homepage: https://www.openssh.com/
Standards-Version: 4.6.2
Vcs-Browser: https://salsa.debian.org/ssh-team/openssh
Vcs-Git: https://salsa.debian.org/ssh-team/openssh.git
Testsuite: autopkgtest
Testsuite-Triggers: adduser, devscripts, dropbear, haveged, krb5-admin-server, krb5-kdc, openssl, putty-tools, python3-twisted, sudo, sysvinit-utils, xinetd
Build-Depends: debhelper (>= 13.1~), debhelper-compat (= 13), dh-exec, dh-runit (>= 2.8.8), dh-sequence-movetousr, libaudit-dev [linux-any], libedit-dev, libfido2-dev (>= 1.5.0) [linux-any], libgtk-3-dev <!pkg.openssh.nognome>, libkrb5-dev | heimdal-dev, libpam0g-dev | libpam-dev, libselinux1-dev [linux-any], libssl-dev (>= 1.1.1), libwrap0-dev | libwrap-dev, libwtmpdb-dev, pkgconf, zlib1g-dev
Package-List:
 openssh-client deb net standard arch=any
 openssh-client-gssapi deb net optional arch=all
 openssh-client-udeb udeb debian-installer optional arch=any profile=!noudeb profile:v1=!noudeb
 openssh-server deb net optional arch=any
 openssh-server-gssapi deb net optional arch=all
 openssh-server-udeb udeb debian-installer optional arch=any profile=!noudeb profile:v1=!noudeb
 openssh-sftp-server deb net optional arch=any
 openssh-tests deb net optional arch=any
 ssh deb net optional arch=all
 ssh-askpass-gnome deb gnome optional arch=any profile=!pkg.openssh.nognome profile:v1=!pkg.openssh.nognome
Checksums-Sha1:
 ac4205e827aea383bf316a33a0e2d5b66b85fcf8 1972675 openssh_10.0p1.orig.tar.gz
 9623202a5dd2cee22dc5bdbe73144d15730b1f97 833 openssh_10.0p1.orig.tar.gz.asc
 5322cbd663e2d9e72726ec01a88ebd49c767a517 215600 openssh_10.0p1-7+deb13u4.debian.tar.xz
Checksums-Sha256:
 021a2e709a0edf4250b1256bd5a9e500411a90dddabea830ed59cef90eb9d85c 1972675 openssh_10.0p1.orig.tar.gz
 f71cf3240516ce59c2240532143982fcd97e2e286e6eb1eb6c3080a1ec012a04 833 openssh_10.0p1.orig.tar.gz.asc
 102e1065030c6002acabd7f896eeba1462bf54b4d7393bac34b0308312868ec6 215600 openssh_10.0p1-7+deb13u4.debian.tar.xz
Files:
 689148621a2eaa734497b12bed1c5202 1972675 openssh_10.0p1.orig.tar.gz
 1c0cb23a67bd4e5d25a8dc423ed65a5e 833 openssh_10.0p1.orig.tar.gz.asc
 cd617a64903b9e5e723c21983348b5e0 215600 openssh_10.0p1-7+deb13u4.debian.tar.xz
Dgit: 36a575b8062d92453378c8bf3846fd705e96be0b debian archive/debian/1%10.0p1-7+deb13u4 https://git.dgit.debian.org/openssh
Git-Tag-Info: tag=1d2a4689aeb611f9744c168417a8f213d84a2348 fp=ac0a4ff12611b6fccf01c111393587d97d86500b
Git-Tag-Tagger: Colin Watson <cjwatson@debian.org>

-----BEGIN PGP SIGNATURE-----

iQIzBAEBCgAdFiEEN02M5NuW6cvUwJcqYG0ITkaDwHkFAmn7NjYACgkQYG0ITkaD
wHkNjg/+IsJLJLRUP3/3iwW+HYTcqPnCfwtpUT5PtPVLQm5gYnvqpbdJVGSJKHBn
CfihaJ0wsu/SWOV49sAuWw/lMBe12fO2mZRxCNSCXxgTSzmibrHJX3dl3XpiEUpo
3oFNLUhs09+aXy+dxKk2expXoShe1OUcmgksYkYa8/FQ6nnw2tL/sBurR2ayDrna
F+Un2u0qcREkcTLBn2utNPO5mMaZGBqaHlyqkMunggQe+jzJhQ1pVyGsJn7tX+a3
fM6ifGTQg8pkOWS50fi4M7nQNQhdcWjMhFjvLKA5QzRM0zWe3rDEBGRAfFD+pzY+
FOYOKfIdo6jWFkpUo5BQuK8NNcnNewm9uB1cwLsOK8IhhhO8B0R8/efPNpKdf0sl
sUmtDE4hNVJW4jtiMNCtlltd95c2NJl0ap7SMZeIh19O780ChDjBQS50j/j/xU8i
ZrCogr1IdFUWx03zswVTVxL4DrNL9d9WvM4mWwv2jlz2AtGJwg5KFmUI4QQmrZce
HIP5DfZoMKesAVRHjLPGwv/tIu32SUdKNIUx284n5c4Ez8izlBQ8Lfl9A+iZPRyc
WHjz03nPEEJKLsUWSJYdqvEpSRDvuNusG7xdlYh52Ii7H93nwF1IpMrFDyrOJuhG
S5wF/1JTL6NJ46HQpq6K5SzSMRCUQj66oq1x9b5emuKxX0JlZtQ=
=JyfZ
-----END PGP SIGNATURE-----
