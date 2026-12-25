# SPDX-License-Identifier: MIT
SUMMARY = "Task that incorrectly incorporates scheduling resources into its inputs"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report() {
    printf '%s\n' "${BB_NUMBER_THREADS}"
}
do_ubs_report[vardeps] += "BB_NUMBER_THREADS"
addtask ubs_report

UBS_TEST_MAKE = "${PARALLEL_MAKE}"
do_ubs_parallel() {
    printf '%s\n' "${UBS_TEST_MAKE}"
}
addtask ubs_parallel
