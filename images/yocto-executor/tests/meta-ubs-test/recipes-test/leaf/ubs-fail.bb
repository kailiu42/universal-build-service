# SPDX-License-Identifier: MIT
SUMMARY = "Deliberate failure with an independent successful target"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report() {
    bbfatal "contract test failure"
}
addtask ubs_report
