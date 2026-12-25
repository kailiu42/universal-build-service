# SPDX-License-Identifier: MIT
SUMMARY = "Consumer of a leaf task"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report() {
    :
}
do_ubs_report[depends] = "ubs-leaf:do_ubs_report"
addtask ubs_report
