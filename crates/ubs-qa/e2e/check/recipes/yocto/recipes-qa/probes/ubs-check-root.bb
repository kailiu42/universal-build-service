# SPDX-License-Identifier: MIT
SUMMARY = "Common closure root for inverse recipe check policies"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

inherit deploy

do_deploy() {
    install -d "${DEPLOYDIR}"
    printf '%s\n' 'ubs-check-root deployment' >"${DEPLOYDIR}/ubs-check-root.txt"
}
addtask deploy

do_ubs_report[depends] = "virtual/ubs-policy-a:do_ubs_report ubs-check-a-native:do_ubs_report ubs-check-b:do_ubs_report"
do_ubs_report() {
    :
}
addtask ubs_report after do_deploy
