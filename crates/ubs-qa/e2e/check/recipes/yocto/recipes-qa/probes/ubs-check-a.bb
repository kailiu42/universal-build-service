# SPDX-License-Identifier: MIT
SUMMARY = "Check-policy probe with target, native, ptest payload and package QA"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

inherit deploy ptest

PROVIDES:append:class-target = " virtual/ubs-policy-a"
BBCLASSEXTEND = "native"
PTEST_ENABLED:class-target = "1"
PTEST_PATH = "/opt/${BPN}/ptest"
FILESEXTRAPATHS:prepend := "${THISDIR}:"
SRC_URI:append:class-target = " file://run-ptest"
UBS_PROBE_FAIL_A ?= "0"
UBS_PROBE_BAD_QA ?= "0"
UBS_PROBE_NATIVE_SKIP_A ?= "0"

probe_pre() {
    printf 'UBS_YOCTO_PRE %s\n' "${PN}"
}
probe_post() {
    printf 'UBS_YOCTO_POST %s\n' "${PN}"
}
do_check() {
    printf 'UBS_YOCTO_ENTER %s\n' "${PN}"
}
do_check:append:class-target() {
    if [ "${UBS_PROBE_FAIL_A}" = 1 ]; then
        printf 'UBS_YOCTO_FAIL %s\n' "${PN}"
        exit 87
    fi
}
do_check[prefuncs] += "probe_pre"
do_check[postfuncs] += "probe_post"
addtask check

do_ptest() {
    printf 'UBS_YOCTO_PTEST_EXEC %s\n' "${PN}"
}
addtask ptest

do_install_ptest() {
    install -Dm755 "${WORKDIR}/run-ptest" "${D}${PTEST_PATH}/run-ptest"
}

# Use OE's actual ptest split, Debian package writer and QA. Apply native
# noexec only in the independent BitBake baseline, never in the UBS case.
ERROR_QA:append:class-target = " ubs-check-fixture"
QARECIPETEST[ubs-check-fixture] = "ubs_check_fixture_qa"
addtask package_qa after do_check do_ptest
def ubs_check_fixture_qa(pn, d, messages):
    if d.getVar("UBS_PROBE_BAD_QA") == "1":
        import oe.qa
        oe.qa.handle_error("ubs-check-fixture", "UBS_YOCTO_BAD_QA " + pn, d)

python () {
    if d.getVar("UBS_PROBE_NATIVE_SKIP_A") == "1":
        for task in ("do_check", "do_ptest"):
            d.setVarFlag(task, "noexec", "1")
    if not bb.data.inherits_class("native", d):
        bb.build.addtask("do_ubs_report", "", "do_package_write_deb do_package_qa", d)
}

do_deploy() {
    install -d "${DEPLOYDIR}"
    printf '%s\n' "${PN} deployment" >"${DEPLOYDIR}/${PN}.txt"
}
addtask deploy

do_ubs_report() {
    :
}
addtask ubs_report after do_check do_ptest do_deploy
