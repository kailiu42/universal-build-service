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

UBS_TEST_CAPTURE := "${UBS_TEST_MAKE}"
do_ubs_immediate() {
    printf '%s\n' "${UBS_TEST_CAPTURE}"
}
addtask ubs_immediate

UBS_TEST_THREADS := "${@d.getVar('BB_NUMBER_THREADS')}"
UBS_TEST_THREAD_CAPTURE := "${UBS_TEST_THREADS}"
UBS_TEST_THREAD_CAPTURE += "suffix"
do_ubs_immediate_threads() {
    printf '%s\n' "${UBS_TEST_THREAD_CAPTURE}"
}
addtask ubs_immediate_threads

UBS_TEST_OVERWRITTEN := "${PARALLEL_MAKE}"
UBS_TEST_OVERWRITTEN = "constant"
UBS_TEST_INACTIVE = "constant"
UBS_TEST_INACTIVE:unmatched := "${BB_NUMBER_THREADS}"
do_ubs_immediate_excluded() {
    printf '%s\n' "${UBS_TEST_CAPTURE}" "${UBS_TEST_OVERWRITTEN}" "${UBS_TEST_INACTIVE}"
}
do_ubs_immediate_excluded[vardepsexclude] += "UBS_TEST_CAPTURE"
addtask ubs_immediate_excluded
