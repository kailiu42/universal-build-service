# SPDX-License-Identifier: MIT
SUMMARY = "A build-time check whose output is consumed by deployment"
LICENSE = "CLOSED"
INHIBIT_DEFAULT_DEPS = "1"

inherit deploy

do_check[cleandirs] = "${D}/ubs-check-output"
do_check() {
    printf '%s\n' "check-generated deployment" > "${D}/ubs-check-output/result.txt"
}
addtask check

# The deployment succeeds even without this optional file. Skipping the
# producer would silently remove an artifact from an otherwise successful build.
do_deploy() {
    if [ -f "${D}/ubs-check-output/result.txt" ]; then
        install -Dm644 "${D}/ubs-check-output/result.txt" "${DEPLOYDIR}/ubs-check-artifact.txt"
    fi
}
addtask deploy after do_check
