# SPDX-License-Identifier: MIT
SUMMARY = "Capture the signature received by an unstamped BitBake task"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

do_ubs_report[nostamp] = "1"
python do_ubs_report() {
    from pathlib import Path
    Path(d.getVar("TOPDIR"), "nostamp-unihash").write_text(d.getVar("BB_UNIHASH"))
}
addtask ubs_report
