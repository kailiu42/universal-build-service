# SPDX-License-Identifier: MIT
FILESEXTRAPATHS:prepend := "${THISDIR}/files:"
SRC_URI:append = " file://release-marker.c"
INHIBIT_DEFAULT_DEPS = "0"

do_compile() {
    ${CC} ${CFLAGS} ${LDFLAGS} '-DLEAF_MARKER="${UBS_PRECISE_LEAF_MARKER}"' \
        "${WORKDIR}/release-marker.c" -o ubs-release-marker
}

do_install:append() {
    install -d "${D}${bindir}"
    install -m 0755 ubs-release-marker "${D}${bindir}/ubs-release-marker"
}
