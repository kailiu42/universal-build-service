# SPDX-License-Identifier: GPL-2.0-only
"""Apply the frozen recipe policy through BitBake's native noexec path."""

from os.path import join, normpath
from pathlib import PurePosixPath

from build_observations import recipe_unit, task_unit
from plan import TASK, UNIT, _source


TEST_TASKS = frozenset(("do_check", "do_test", "do_ptest"))
_METADATA = "ubs_check_metadata"
_ARTIFACT_ROOTS = (
    "D", "PKGD", "PKGDEST", "PKGDESTWORK", "PKGDATA_DIR", "PKGDATA_DIR_SDK",
    "DEPLOYDIR", "IMGDEPLOYDIR", "IMAGE_ROOTFS", "SDKDEPLOYDIR", "SDK_DEPLOY",
    "DEPLOY_DIR", "DEPLOY_DIR_IMAGE", "DEPLOY_DIR_RPM", "DEPLOY_DIR_IPK",
    "DEPLOY_DIR_DEB", "DEPLOY_DIR_TAR", "DEPLOY_DIR_TOOLS",
)


def _declares_artifact_directory(data, task):
    # BitBake creates dirs (the last is cwd) and recreates cleandirs. Neither
    # alone implies output: only declarations in OE artifact trees count.
    prefuncs = (data.getVarFlag(task, "prefuncs") or "").split()
    postfuncs = (data.getVarFlag(task, "postfuncs") or "").split()
    roots = None
    for function in (task, *prefuncs, *postfuncs):
        for flag in ("dirs", "cleandirs"):
            for path in (data.getVarFlag(function, flag) or "").split():
                if roots is None:
                    top = data.getVar("TOPDIR")
                    roots = tuple(PurePosixPath(normpath(join(top, value)))
                                  for name in _ARTIFACT_ROOTS if (value := data.getVar(name)))
                directory = PurePosixPath(normpath(join(top, path)))
                if any(directory.is_relative_to(root) for root in roots):
                    return True
    return False


def _bind(runqueue, project_enabled, overrides, layers):
    from bb.cache import virtualfn2realfn

    owners, recipes, decisions, selected = {}, {}, {}, {}
    disabled, applicable = set(), set()
    for tid in runqueue.runtaskentries:
        fn, task = tid.rsplit(":", 1)
        if fn not in recipes:
            realfile, variant, mc = virtualfn2realfn(fn)
            # The runqueue has already selected its providers. Variants of
            # that file share a policy even when their BitBake PNs differ.
            if realfile not in decisions:
                decisions[realfile] = (overrides.get(_source(layers, realfile), project_enabled)
                                       if overrides else project_enabled)
            cache = runqueue.dataCaches[mc]
            task_deps = cache.task_deps[fn]
            bpn, output_tasks = task_deps[_METADATA]
            inherited = cache.inherits.get(fn) or ()
            inherits = {name for name in ("native", "nativesdk")
                        if any(path.endswith(f"/{name}.bbclass") for path in inherited)}
            recipes[fn] = (recipe_unit(cache.pkg_fn[fn], variant, inherits, bpn, mc),
                           task_deps, output_tasks, decisions[realfile])
        base, task_deps, output_tasks, enabled = recipes[fn]
        unit = task_unit(base, task)
        if not UNIT.fullmatch(unit) or not TASK.fullmatch(task):
            raise ValueError(f"BitBake unit or task cannot be represented: {unit}:{task}")
        if owners.setdefault(unit, fn) != fn:
            raise ValueError(f"multiple BitBake recipes map to OBS unit {unit}")
        if enabled:
            continue
        disabled.add(unit)
        if task not in TEST_TASKS:
            continue
        applicable.add(unit)
        if tid in runqueue.target_tids:
            raise ValueError(f"check policy conflicts with explicitly requested {unit}:{task}")
        if tid in runqueue.runq_setscene_tids or task in output_tasks:
            raise ValueError(f"check policy cannot skip output-producing {unit}:{task}")
        if task not in task_deps.get("noexec", ()):
            selected[tid] = (task_deps, task)

    return selected, disabled - applicable


def install(project_enabled, overrides, layers):
    from bb.build import _task_data
    from bb.cache import CoreRecipeInfo
    from bb.runqueue import RunQueue, RunQueueExecute, runQueuePrepare

    capture = CoreRecipeInfo.__init__
    initialize = RunQueueExecute.__init__
    execute = RunQueue._execute_runqueue

    def capture_recipe(info, filename, data):
        capture(info, filename, data)
        if not info.skipped:
            output_tasks = set((data.getVar("SSTATETASKS") or "").split())
            output_tasks.update(task for task in TEST_TASKS
                                if any(data.getVarFlag(task, flag, False) for flag in
                                       ("sstate-inputdirs", "sstate-outputdirs", "sstate-plaindirs")))
            output_tasks.update(task for task in TEST_TASKS.intersection(info.tasks) - output_tasks
                                if _declares_artifact_directory(_task_data(filename, task, data), task))
            info.task_deps = {**info.task_deps, _METADATA: (
                data.getVar("BPN"), output_tasks & TEST_TASKS)}

    def set_noexec(queue):
        for task_deps, task in queue.ubs_check_flags:
            previous = task_deps.get("noexec")
            queue.ubs_check_original.append((task_deps, previous))
            task_deps["noexec"] = [*(previous or ()), task]

    def initialize_with_policy(executor, queue):
        # Both releases have finalized the graph and signatures here, but have
        # not yet initialized setscene. The cooker owns the only task flag we
        # change; BitBake still decides setscene coverage, stamps and execution.
        try:
            selected, inapplicable = _bind(queue.rqdata, project_enabled, overrides, layers)
        except (KeyError, ValueError) as error:
            # Both cookers turn SystemExit into a failed build command.
            raise SystemExit(f"UBS check policy: {error}") from error
        queue.ubs_check_tasks = sorted(selected)
        queue.ubs_check_inapplicable = sorted(inapplicable)
        queue.ubs_check_flags = tuple(selected.values())
        set_noexec(queue)
        initialize(executor, queue)

    def execute_with_policy(queue):
        # Recipe caches are shared with a possible reprepare after failure.
        # Apply flags only while BitBake dispatches this prepared runqueue.
        queue.ubs_check_original = []
        try:
            if queue.state == runQueuePrepare:
                queue.ubs_check_tasks = ()
                queue.ubs_check_inapplicable = ()
                queue.ubs_check_flags = ()
            elif queue.ubs_check_flags:
                set_noexec(queue)
            return execute(queue)
        finally:
            for task_deps, previous in reversed(queue.ubs_check_original):
                if previous is None:
                    del task_deps["noexec"]
                else:
                    task_deps["noexec"] = previous

    CoreRecipeInfo.cachefile = "bb_cache_ubs_check_2.dat"
    CoreRecipeInfo.__init__ = capture_recipe
    RunQueueExecute.__init__ = initialize_with_policy
    RunQueue._execute_runqueue = execute_with_policy
