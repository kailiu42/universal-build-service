# SPDX-License-Identifier: MIT
SUMMARY = "Job-local native revision cache probe"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"
PACKAGE_ARCH = "all"

python do_packagedata() {
    import oe.prservice

    version = d.getVar("PRAUTOINX")
    arch = d.getVar("PACKAGE_ARCH")
    with oe.prservice.prserv_make_conn(d) as pr:
        a, aa, b, bb_pr = [pr.getPR(version, arch, payload * 64) for payload in ("a", "a", "b", "b")]
    if a != aa or b != bb_pr or b != a + 1:
        bb.fatal("unexpected private PR history: %s" % ([a, aa, b, bb_pr],))
}
addtask packagedata

# This target probes the native PR exchange, not package production. Do not
# pull OE's unrelated compiler and packaging closure into this offline fixture.
python () {
    for task in tuple(d.getVar("__BBTASKS", False) or []):
        if task != "do_packagedata":
            bb.build.deltask(task, d)
    for flag in ("depends", "rdepends", "deptask", "rdeptask", "recrdeptask"):
        d.delVarFlag("do_packagedata", flag)
}
