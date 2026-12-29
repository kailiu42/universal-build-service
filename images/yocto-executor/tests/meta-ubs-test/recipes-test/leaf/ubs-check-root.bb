# SPDX-License-Identifier: MIT
SUMMARY = "Report root for the cached dependency"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report() {
    :
}
do_ubs_report[depends] = "ubs-check-dependency:do_deploy"
addtask ubs_report
