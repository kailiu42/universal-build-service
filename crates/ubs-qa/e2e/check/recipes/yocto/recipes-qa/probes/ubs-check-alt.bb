# SPDX-License-Identifier: MIT
SUMMARY = "Unselected alternate provider for the check-policy probe"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"
PROVIDES += "virtual/ubs-policy-a"

do_ubs_report() {
    bbfatal "UBS_YOCTO_UNEXPECTED_PROVIDER"
}
addtask ubs_report
