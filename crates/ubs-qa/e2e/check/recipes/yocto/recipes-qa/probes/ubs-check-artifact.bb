# SPDX-License-Identifier: MIT
SUMMARY = "Output-producing independent task must not be silently skipped"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"
inherit deploy

do_check[cleandirs] = "${D}/ubs-check-output"
do_check() {
    printf '%s\n' 'check-generated deployment' >"${D}/ubs-check-output/result.txt"
}
addtask check

do_deploy() {
    if [ -f "${D}/ubs-check-output/result.txt" ]; then
        install -Dm644 "${D}/ubs-check-output/result.txt" "${DEPLOYDIR}/ubs-check-artifact.txt"
    fi
}
addtask deploy after do_check
