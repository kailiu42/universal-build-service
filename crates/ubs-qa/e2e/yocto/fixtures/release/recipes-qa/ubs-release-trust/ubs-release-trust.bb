# SPDX-License-Identifier: MIT
SUMMARY = "Public feed trust anchor for the UBS release acceptance image"
LICENSE = "CLOSED"
SRC_URI = "file://feed-key.asc"
S = "${WORKDIR}"

inherit allarch

do_install() {
    install -d "${D}${sysconfdir}/ubs-release"
    install -m 0644 "${WORKDIR}/feed-key.asc" "${D}${sysconfdir}/ubs-release/feed-key.asc"
}
