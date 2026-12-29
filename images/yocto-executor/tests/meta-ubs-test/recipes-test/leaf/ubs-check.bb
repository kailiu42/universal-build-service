# SPDX-License-Identifier: MIT
SUMMARY = "Independent build-time check with target and native variants"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

inherit deploy ptest

PROVIDES:append:class-target = " virtual/ubs-check"
PTEST_ENABLED:class-target = "1"
BBCLASSEXTEND = "native"

ubs_check_pre() {
    touch "${TOPDIR}/${PN}.check-pre"
}

do_check() {
    touch "${TOPDIR}/${PN}.check-body"
}

ubs_check_post() {
    touch "${TOPDIR}/${PN}.check-post"
}
ubs_check_post:append:class-target() {
    bbfatal "target check failed in its post-function"
}

do_check[prefuncs] += "ubs_check_pre"
do_check[postfuncs] += "ubs_check_post"
addtask check

do_compile_ptest() {
    printf '%s\n' '#!/bin/sh' 'echo "PASS: ubs-check"' > "${B}/run-ptest"
}

# Package the script with OE's real ptest split and Debian package writer.
# The script needs no toolchain, and the image already provides dpkg-deb.
PTEST_PATH = "/opt/${BPN}/ptest"
DPKG_BUILDCMD = "/usr/bin/dpkg-deb --root-owner-group"
PACKAGE_DEPENDS = ""
PACKAGEFUNCS:remove = "package_do_filedeps package_do_shlibs package_do_pkgconfig read_shlibdeps package_depchains"
deltask do_patch
deltask do_compile
deltask do_install_ptest_base
python () {
    for task in ("do_install", "do_package", "do_package_setscene", "do_package_write_deb"):
        d.delVarFlag(task, "fakeroot")
        d.setVarFlag(task, "depends", "")
    d.delVarFlag("do_package_write_deb", "rdeptask")
}
do_install_ptest() {
    install -Dm755 "${B}/run-ptest" "${D}${PTEST_PATH}/run-ptest"
}
do_install() {
    do_install_ptest
}

# Run real QA on the split package, except for tests that require pseudo.
# Wait for the writer to finish updating the split tree's control files.
addtask package_qa after do_package_write_deb
do_package_qa[depends] = ""
do_package_qa[rdeptask] = ""
QADEPENDS = ""
FAKEROOT_QA = ""
ERROR_QA:remove = "host-user-contaminated"
WARN_QA:append = " ubs-contract-probe"
QARECIPETEST[ubs-contract-probe] = "ubs_contract_qa_probe"
def ubs_contract_qa_probe(pn, d, messages):
    from pathlib import Path
    Path(d.getVar("TOPDIR"), pn + ".package-qa").touch()

do_ubs_ptest_archive() {
    /usr/bin/dpkg-deb -x "${DEPLOY_DIR_DEB}/${PACKAGE_ARCH}/${PN}-ptest_"*.deb "${TOPDIR}/ptest-archive"
}
addtask ubs_ptest_archive after do_package_write_deb

do_deploy() {
    install -d "${DEPLOYDIR}"
    printf '%s\n' "${PN} deployment" > "${DEPLOYDIR}/${PN}.txt"
}
addtask deploy

do_ubs_report() {
    :
}
addtask ubs_report after do_check do_deploy
