# SPDX-License-Identifier: MIT
SUMMARY = "Target blocked by a failed prerequisite"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report() {
    bbfatal "this task must not run"
}
do_ubs_report[depends] = "ubs-fail:do_ubs_report"
addtask ubs_report
