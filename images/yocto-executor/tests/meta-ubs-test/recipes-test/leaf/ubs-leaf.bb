# SPDX-License-Identifier: MIT
SUMMARY = "Leaf with a task shared by target, native and multilib variants"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"
BBCLASSEXTEND = "native"

UBS_TEST_GREETING = "hello"
do_ubs_report() {
    printf '%s\n' "${UBS_TEST_GREETING}" > "${T}/greeting"
}
addtask ubs_report
