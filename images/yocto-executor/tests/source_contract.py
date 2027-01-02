# SPDX-License-Identifier: GPL-2.0-only
"""Source regressions using the release's real offline BitBake."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

from https_fixture import BODY, PORT, TOKEN, create_certificate


SOURCE_RECIPE = (
    'LICENSE = "CLOSED"\nINHIBIT_DEFAULT_DEPS = "1"\n'
    # Keep the stock fetch and unpack while excluding unrelated build/package
    # task dependencies from these source-only fixtures.
    'python () {\n'
    '    for task in tuple(d.getVar("__BBTASKS", False) or []):\n'
    '        if task not in ("do_fetch", "do_unpack"):\n'
    '            bb.build.deltask(task, d)\n'
    '}\n'
)
SOURCE_CONF = 'BBMASK += "/opt/ubs/oe-core/meta/recipes-"\n'


def source_contract(contract, stock):
    layer = contract.snapshot(stock, "source-layer")
    repo = layer / "source"
    repo.mkdir()

    def git(*args):
        return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()

    def commit(content):
        (repo / "hello").write_text(content)
        git("add", "hello")
        git("-c", "user.name=Contract", "-c", "user.email=contract@invalid",
            "commit", "-qm", "fixture")
        return git("rev-parse", "HEAD")

    git("init", "--quiet", "--initial-branch=main")
    old = commit("old source payload\n")
    recipes = layer / "recipes-test/leaf"
    pn = "ubs-refresh"
    target = [f"{pn}:fetch"]
    common = SOURCE_RECIPE
    uri = "git:///ubs/layers/test/source;protocol=file;branch=main"
    (recipes / f"{pn}.bb").write_text(common + f'SRC_URI = "{uri}"\nSRCREV = "{old}"\n')

    def invoke(name, mode="plan", *, conf="", targets=target, **kwargs):
        return contract.invoke(
            name, layer, mode, targets=targets,
            local_conf=SOURCE_CONF + conf, **kwargs,
        )

    def plan_downloads(name, **kwargs):
        plan, _ = invoke(name, **kwargs)
        [unit] = [item for item in plan["units"] if item["unit"] == pn]
        return unit.get("downloads", [])

    def offline_checkout(name, content, shallow, **kwargs):
        # A file-protocol SRC_URI must not mask a bad mirror in an offline build.
        hidden = repo.with_name("unavailable")
        repo.rename(hidden)
        try:
            result, log = invoke(name, "build", targets=[f"{pn}:unpack"], **kwargs)
        finally:
            hidden.rename(repo)
        [unit] = result["units"]
        assert unit["status"]["code"] == "succeeded", f"{result}\n{log}"
        [payload] = (contract.scratch / name / "tmp/work").glob("**/git/hello")
        assert payload.read_text() == content
        assert (payload.parent / ".git/shallow").is_file() == shallow
        return unit["status"]["actual_signature"]

    generate_shallow = 'BB_GIT_SHALLOW = "1"\nBB_GENERATE_SHALLOW_TARBALLS = "1"\n'
    consume_shallow = 'BB_GIT_SHALLOW = "1"\nBB_GENERATE_SHALLOW_TARBALLS = "0"\n'
    [old_shallow] = plan_downloads("source-old-shallow-plan", conf=generate_shallow)
    old_shallow_name = old_shallow["filename"]
    assert old_shallow_name.startswith("gitshallow_"), old_shallow
    assert "revisions" not in old_shallow, old_shallow
    invoke("source-old-shallow-fetch", "fetch", conf=generate_shallow,
           downloads={pn: [old_shallow]})
    mirror = contract.scratch / "source-mirror"
    shutil.copytree(contract.mirror, mirror, copy_function=os.link)
    shutil.copyfile(contract.scratch / "source-old-shallow-fetch/downloads" / old_shallow_name,
                    mirror / old_shallow_name)
    assert not plan_downloads("source-old-shallow-hit", conf=consume_shallow, mirror=mirror)

    [required] = plan_downloads("source-old-plan")
    filename = required["filename"]
    assert filename.startswith("git2_"), required
    assert required["revisions"] == [{"revision": old, "branch": "main"}], required
    selection = {pn: [required]}
    fetched, log = invoke("source-old-fetch", "fetch", downloads=selection)
    assert not fetched["failures"], (fetched, log)
    phases = [line for line in log.splitlines() if line.startswith("[ubs-phase] ")]
    assert phases[-2].partition(" msg=")[0] == (
        "[ubs-phase] event=start phase=inputs_fetch source=bitbake format=yocto "
        'command="bitbake -b -f -c fetch"'
    ), phases
    assert re.fullmatch(
        r"\[ubs-phase\] event=end phase=inputs_fetch source=bitbake format=yocto "
        r"status=ok duration_ms=[0-9]+ exit_code=0", phases[-1],
    ), phases
    [original] = fetched["downloads"]
    assert original["filename"] == filename, fetched
    shutil.copyfile(contract.scratch / "source-old-fetch/downloads" / filename, mirror / filename)
    before = hashlib.sha256((mirror / filename).read_bytes()).hexdigest()
    assert not plan_downloads("source-old-hit", mirror=mirror)
    offline_checkout("source-old-shallow-build", "old source payload\n", True,
                     conf=consume_shallow, mirror=mirror)

    new = commit("new source payload\n")
    pinned = {"mirror": mirror, "revisions": {pn: new}}
    [new_shallow] = plan_downloads("source-new-shallow-plan", conf=generate_shallow, **pinned)
    new_shallow_name = new_shallow["filename"]
    assert new_shallow_name != old_shallow_name and new_shallow_name.startswith("gitshallow_")
    # Simulate a wrong-revision shallow artifact stored under the expected name.
    stale_shallow = mirror / new_shallow_name
    shutil.copyfile(mirror / old_shallow_name, stale_shallow)
    stale_digest = hashlib.sha256(stale_shallow.read_bytes()).hexdigest()
    refreshed = {**required, "revisions": [{"revision": new, "branch": "main"}]}
    assert plan_downloads("source-new-plan", conf=consume_shallow, **pinned) == [refreshed]
    fetched, _ = invoke("source-refetch", "fetch", conf=consume_shallow,
                        downloads={pn: [refreshed]}, **pinned)
    [replacement] = fetched["downloads"]
    assert replacement["filename"] == filename and replacement["sha256"] != before, fetched
    assert hashlib.sha256((mirror / filename).read_bytes()).hexdigest() == before
    shutil.copyfile(contract.scratch / "source-refetch/downloads" / filename, mirror / filename)
    plan, _ = invoke("source-new-hit", targets=[f"{pn}:unpack"], conf=consume_shallow, **pinned)
    [unit] = plan["units"]
    assert not unit.get("downloads"), unit
    actual = offline_checkout("source-new-build", "new source payload\n", False,
                              conf=consume_shallow, **pinned)
    assert actual == unit["signature"]
    assert not (contract.scratch / "source-new-build/downloads" / new_shallow_name).exists()
    assert hashlib.sha256(stale_shallow.read_bytes()).hexdigest() == stale_digest
    assert not plan_downloads("source-old-still-present", mirror=mirror)

    # The preferred version must not be overwritten by a nonpreferred AUTOREV
    # sibling. Named fixed revisions, on the other hand, retain precedence.
    dynamic = recipes / "ubs-mixed_1.0.bb"
    fixed = recipes / "ubs-mixed_2.0.bb"
    dynamic.write_text(common + f'SRC_URI = "{uri}"\nSRCREV = "${{AUTOREV}}"\n')
    fixed.write_text(common + f'SRC_URI = "{uri}"\nSRCREV = "{old}"\n')
    invoke("source-conflicting-versions", "resolve",
           error=r"ubs-mixed: .*changes the fixed revision")
    fixed.write_text(common + f'SRC_URI = "{uri};name=fixed"\nSRCREV_fixed = "{old}"\n')
    two_sources = (common + f'SRC_URI = "{uri} {uri};name=aux"\n'
                   'SRCREV = "${AUTOREV}"\nSRCREV_FORMAT = "default_aux"\n')
    dynamic.write_text(two_sources +
                       f'SRCREV_aux = "${{@d.getVar(\'SRCREV:pn-ubs-mixed\') or {old!r}}}"\n')
    invoke("source-conflicting-scm", "resolve",
           error=r"ubs-mixed: .*changes the fixed revision selected by SRCREV_aux")
    dynamic.write_text(two_sources + f'SRCREV_aux = "{old}"\n')
    resolved, _ = invoke("source-compatible-versions", "resolve")
    assert resolved["revisions"] == {"ubs-mixed": new}, resolved
    dynamic.unlink()
    fixed.unlink()

    git("branch", "other", new)
    sibling_pn = "ubs-refresh-other"
    sibling = recipes / f"{sibling_pn}.bb"
    sibling_uri = uri.replace("branch=main", "branch=other")
    sibling.write_text(common + f'SRC_URI = "{sibling_uri}"\nSRCREV = "{new}"\n')
    union_targets = [*target, f"{sibling_pn}:fetch"]
    plan, _ = invoke("source-union-plan", targets=union_targets)
    selection = {
        unit["pn"]: unit["downloads"] for unit in plan["units"] if unit["pn"] in {pn, sibling_pn}
    }
    assert selection[pn] == [required], selection
    [other] = selection[sibling_pn]
    assert other["filename"] == filename, selection
    assert other["revisions"] == [{"revision": new, "branch": "other"}], selection
    fetched, log = invoke("source-union-fetch", "fetch", targets=union_targets,
                          downloads=selection)
    assert not fetched["failures"], (fetched, log)
    [union] = fetched["downloads"]
    assert union["filename"] == filename and union["source_uri"] in {uri, other["source_uri"]}, fetched
    union_mirror = contract.scratch / "source-union-mirror"
    shutil.copytree(contract.mirror, union_mirror, copy_function=os.link)
    shutil.copyfile(contract.scratch / "source-union-fetch/downloads" / filename,
                    union_mirror / filename)
    plan, _ = invoke("source-union-hit", targets=union_targets, mirror=union_mirror)
    assert all(not unit.get("downloads") for unit in plan["units"]), plan
    authenticated_archive_contract(contract, layer, mirror=mirror)


def authenticated_archive_contract(contract, layer, mirror=None):
    if mirror is None:
        mirror = contract.scratch / "archive-mirror"
        shutil.copytree(contract.mirror, mirror, copy_function=os.link)
    recipes = layer / "recipes-test/leaf"

    def invoke(name, mode="plan", *, conf="", **kwargs):
        return contract.invoke(name, layer, mode, local_conf=SOURCE_CONF + conf, **kwargs)

    # Real pinned BitBake rewrites the HTTP origin before invoking the managed
    # HTTPS command. The origin returns 401 unless it receives the grant.
    cert = contract.scratch / "source-tls"
    grants = contract.scratch / "source-auth"
    cert.mkdir()
    grants.mkdir(mode=0o700)
    create_certificate(cert)
    [loader] = mirror.glob("uninative/*/*.tar.xz")
    (cert / "loader").mkdir()
    os.link(loader, cert / "loader" / loader.name)
    loader.unlink()
    shutil.copyfile(Path(__file__).with_name("https_fixture.py"), layer / "https_fixture.py")
    (grants / "grants.json").write_text(json.dumps([{
        "host": "127.0.0.1", "port": PORT, "path_prefix": "/releases", "authorization": TOKEN,
    }]), encoding="utf-8")
    checksums = hashlib.sha256(BODY).hexdigest()
    urls = {"ubs-a-unavailable": "missing.tar.gz", "ubs-z-archive": "fixture.tar.gz"}
    for recipe, filename in urls.items():
        (recipes / f"{recipe}.bb").write_text(
            SOURCE_RECIPE + f'SRC_URI = "http://127.0.0.1:{PORT}/releases/{filename}"\n'
            f'SRC_URI[sha256sum] = "{checksums}"\n'
        )
    targets = [f"{recipe}:fetch" for recipe in urls]
    stale_archive = mirror / urls["ubs-z-archive"]
    stale_archive.write_bytes(b"wrong inherited bytes")
    plan, _ = invoke("archive-plan", targets=targets, mirror=mirror)
    selection = {}
    for unit in plan["units"]:
        if unit["pn"] not in urls:
            continue
        for entry in unit["downloads"]:
            if entry["filename"].startswith("uninative/"):
                assert selection.setdefault("", [entry]) == [entry]
            else:
                selection.setdefault(unit["pn"], []).append(entry)
    [uninative] = selection[""]
    fetched, log = invoke(
        "archive-fetch", "fetch", targets=targets, downloads=selection,
        mirror=mirror, https_fixture=(cert, grants),
        conf=(
            'MIRRORS = ""\n'
            'PREMIRRORS:prepend = "https://downloads.yoctoproject.org/releases/uninative/.* '
            f'https://127.0.0.1:{PORT}/releases/ "\n'
        ),
    )
    assert set(fetched["failures"]) == {"ubs-a-unavailable"}, (fetched, log)
    by_name = {entry["filename"]: entry for entry in fetched["downloads"]}
    assert len(by_name) == 2, (fetched, log)
    archive = by_name[urls["ubs-z-archive"]]
    assert archive == {**selection["ubs-z-archive"][0], "size": len(BODY)}, (fetched, log)
    assert by_name[uninative["filename"]] == {
        **uninative, "size": (cert / "loader" / loader.name).stat().st_size,
    }, (fetched, log)
    assert stale_archive.read_bytes() == b"wrong inherited bytes"
    assert TOKEN.partition(" ")[2] not in log and TOKEN.partition(" ")[2] not in str(fetched)

    secret = "userinfo-must-not-be-logged"
    malformed = recipes / "ubs-userinfo.bb"
    malformed.write_text(
        SOURCE_RECIPE + f'SRC_URI:task-fetch = "https://user:{secret}@example.invalid/releases/a"\n',
    )
    _, log = invoke("source-rejects-userinfo", "resolve", targets=["ubs-userinfo:fetch"],
                    error="SRC_URI must not embed URL credentials")
    assert secret not in log
