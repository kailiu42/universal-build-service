# SPDX-License-Identifier: GPL-2.0-only
"""Construct a private BitBake session inside an externally isolated job."""

import contextlib
import importlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from log_phase import Phase
from source_transport import AUTH_DIR, load_grants


OBS = Path("/ubs")
TOOL = Path("/opt/ubs")
TOKEN = re.compile(r"[A-Za-z0-9_+][A-Za-z0-9_.+-]*")
PROJECT = re.compile(r"[A-Za-z0-9_+][A-Za-z0-9_.+:-]*")
TARGET = re.compile(r"[A-Za-z0-9_+][A-Za-z0-9_./+:-]*")
COMMIT = re.compile(r"[0-9a-f]{40}")
ASSIGNMENT = re.compile(r"^\s*([\w:+.${}-]+)(?:\[[^]]+\])?\s*(?:[:+?.]?=|=\+|=\.)", re.M)
SSTATE_MIRROR = OBS / "sstate-mirror"
ONLINE_MODES = ("resolve", "fetch")
FETCHCMD_WGET = "/usr/bin/python3 -I " + str(TOOL / "runner/source_transport.py")
FETCHCMD_GIT = FETCHCMD_WGET + " --git"


def token(value, pattern, label):
    if not isinstance(value, str) or not pattern.fullmatch(value):
        raise ValueError(f"invalid {label}")
    return value


def layer_subdir(value):
    if value == ".":
        return value
    if not isinstance(value, str):
        raise ValueError("invalid layer subdir")
    for part in value.split("/"):
        token(part, TOKEN, "layer subdir")
        if part in (".", ".."):
            raise ValueError("invalid layer subdir")
    return value


def _check_policy(value):
    if (not isinstance(value, dict) or value.keys() != {"project_enabled", "overrides"}
            or type(value["project_enabled"]) is not bool
            or not isinstance(value["overrides"], list)):
        raise ValueError("check_policy requires a boolean project_enabled and an overrides array")
    overrides = {}
    for override in value["overrides"]:
        if (not isinstance(override, dict) or override.keys() != {"layer", "recipe_path", "enabled"}
                or type(override["enabled"]) is not bool):
            raise ValueError("check_policy override requires layer, recipe_path and boolean enabled")
        layer = token(override["layer"], PROJECT, "check_policy override layer")
        path = override["recipe_path"]
        if (not isinstance(path, str) or path.startswith("-")
                or any(c == "\\" or ord(c) < 32 or 127 <= ord(c) < 160 for c in path)
                or any(part in ("", ".", "..") for part in path.split("/"))):
            raise ValueError("invalid check_policy override recipe_path")
        key = (layer, path)
        if key in overrides:
            raise ValueError(f"duplicate check_policy override: {layer}/{path}")
        overrides[key] = override["enabled"]
    return value["project_enabled"], overrides


def mount_type(path):
    with open("/proc/self/mountinfo", encoding="utf-8") as mounts:
        for entry in mounts:
            fields, separator, details = entry.partition(" - ")
            if separator and fields.split()[4] == str(path):
                return details.split()[0]
    return None


def check_workspace(path, *, podman, kubernetes=False):
    filesystem = mount_type(path)
    if not filesystem or (not (podman or kubernetes) and filesystem not in ("ext4", "xfs")) \
            or os.statvfs(path).f_flag & os.ST_RDONLY:
        kind = "writable" if podman or kubernetes else "writable xfs or ext4"
        raise RuntimeError(f"mount a private {kind} workspace at /ubs/work")
    if kubernetes:
        if filesystem in ("tmpfs", "ramfs"):
            raise RuntimeError("Kubernetes workspace must be disk-backed")
        with tempfile.TemporaryFile(dir=path) as probe:
            attr = "user.ubs-workspace"
            try:
                os.setxattr(probe.fileno(), attr, b"yes")
                supported = os.getxattr(probe.fileno(), attr) == b"yes"
            except OSError:
                supported = False
            if not supported:
                raise RuntimeError("Kubernetes workspace does not preserve user xattrs")


def readonly_mount(path):
    return bool(mount_type(path) and os.statvfs(path).f_flag & os.ST_RDONLY)


def check_source_auth(mode):
    mounted = mount_type(AUTH_DIR)
    if not mounted and not os.path.lexists(AUTH_DIR / "grants.json"):
        return
    if mode not in ONLINE_MODES:
        raise RuntimeError("source grants are only allowed in resolve and fetch")
    if (not mounted or AUTH_DIR.resolve() != AUTH_DIR
            or not os.statvfs(AUTH_DIR).f_flag & os.ST_RDONLY):
        raise RuntimeError("mount source grants read-only at /ubs/source-auth")
    load_grants(AUTH_DIR)


def bitbake_source(snapshot, commit):
    if not readonly_mount(snapshot):
        raise ValueError("mount the selected BitBake snapshot read-only at /ubs/bitbake")
    marker = snapshot / "commit"
    if marker.is_symlink() or not marker.is_file():
        raise ValueError("BitBake snapshot commit marker is missing")
    if marker.read_text(encoding="ascii").strip() != commit:
        raise ValueError("BitBake snapshot commit does not match bitbake_commit")
    source = snapshot / "source"
    if source.resolve() != source or not (source / "bin/bitbake").is_file() \
            or not (source / "lib/bb/tinfoil.py").is_file():
        raise ValueError("BitBake snapshot source tree is incomplete")
    return source


def validate_datastore(data, expected, top, revisions, *, recipe=False):
    """Check the active datastore, not just the configuration file."""
    for key, value in expected.items():
        actual = data.getVar(key)
        if key == "BBLAYERS":
            actual = " ".join((actual or "").split())
        elif key == "BB_HASHSERVE" and value == "auto":
            if actual == f"unix://{top}/hashserve.sock":
                continue
        elif key == "UNINATIVE_URL":
            value = value.replace("${UNINATIVE_VERSION}", data.getVar("UNINATIVE_VERSION"))
        elif recipe and key == "PARALLEL_MAKE" and not actual:
            # Recipes may intentionally use an empty value to disable parallel make.
            continue
        if (actual or "") != value:
            # Metadata can contain credentials; never print its proposed value.
            raise ValueError(f"UBS-managed variable overridden: {key}")
    if any(data.getVar(key) for key in
           ("BB_HASHSERVE_UPSTREAM", "BB_HASHSERVE_USERNAME", "BB_HASHSERVE_PASSWORD")):
        raise ValueError("UBS-managed hashserv credentials or upstream overridden")
    inherited = set((data.getVar("INHERIT") or "").split())
    if not {"own-mirrors", "uninative", "create-spdx"} <= inherited:
        raise ValueError("UBS-managed INHERIT classes removed")
    if recipe:
        pn = data.getVar("PN")
        if data.getVar(f"PRSERV_HOST_{pn}") is not None:
            raise ValueError("UBS-managed per-recipe PR server overridden")
        revision = revisions.get(pn)
        if revision is not None and data.getVar("SRCREV") != revision:
            raise ValueError(f"UBS-managed variable overridden: SRCREV:pn-{pn}")


class Session:
    def __init__(self, release, mode, request):
        if release != "scarthgap":
            raise ValueError(f"unsupported release: {release}")
        if not isinstance(request, dict) or type(request.get("schema_version")) is not int:
            raise ValueError("expected numeric schema_version")
        if request["schema_version"] != 1:
            raise ValueError("unsupported request schema_version")
        allowed = {"schema_version", "core_project", "targets", "layers", "machine", "distro",
                   "local_conf", "jobs", "cache", "revisions", "bitbake_commit"}
        allowed.update({"plan": {"previous"}, "build": {"units", "check_policy"},
                        "fetch": {"downloads"}}.get(mode, ()))
        if extra := request.keys() - allowed:
            raise ValueError(f"unknown request field: {min(extra)}")
        if mode == "build":
            self.check_policy = _check_policy(request.get("check_policy"))
        self.mode = mode
        self.request = request
        self.top = OBS / "work"
        self.tmp = self.top / "tmp"
        self.mirror = OBS / "downloads"
        self.dl = self.top / "downloads"
        self.artifacts = self.top / "artifacts"
        self.bitbake_commit = token(request.get("bitbake_commit"), COMMIT, "bitbake_commit")
        self.conf = self.top / "conf/ubs-managed.conf"
        self.layers = self._layers()
        targets = request.get("targets")
        if not isinstance(targets, list) or not 1 <= len(targets) <= 256:
            raise ValueError("targets must contain 1–256 BitBake targets")
        for target in targets:
            token(target, TARGET, "target")
            if ".." in target.split("/") or target.startswith(".") or target.endswith("/"):
                raise ValueError("invalid target")
        if len(set(targets)) != len(targets):
            raise ValueError("duplicate target")
        revisions = request.get("revisions", {})
        if not isinstance(revisions, dict):
            raise ValueError("revisions must be a map")
        for pn, revision in revisions.items():
            token(pn, TOKEN, "BitBake PN")
            token(revision, COMMIT, "fixed revision")
        cache = request.get("cache", {})
        if not isinstance(cache, dict) or cache.keys() - {"parse"}:
            raise ValueError("invalid cache configuration")
        if type(cache.get("parse", False)) is not bool or (cache.get("parse") and mode != "plan"):
            raise ValueError("parse cache is writable only in plan mode")
        self.expected = self._managed(cache)
        user_conf = request.get("local_conf", "")
        if not isinstance(user_conf, str) or len(user_conf.encode()) > 65536:
            raise ValueError("local_conf must be a string of at most 65536 bytes")
        protected = set(self.expected) | {"BB_HASHSERVE_UPSTREAM", "BB_HASHSERVE_PASSWORD",
                                         "BB_HASHSERVE_USERNAME", "BBFILE_COLLECTIONS"}
        for match in ASSIGNMENT.finditer(user_conf):
            variable = match[1].split(":", 1)[0]
            if (variable in protected or variable.startswith("PRSERV_HOST_")
                    or variable == "SRCREV" and match[1].startswith("SRCREV:pn-")):
                raise ValueError(f"local_conf assigns UBS-managed variable {match[1]}")
        self.user_conf = user_conf

    def _layers(self):
        core = TOOL / "oe-core"
        stock = token(self.request.get("core_project", "ubs:oe-core"), PROJECT, "core_project")
        layers = [(stock, core, core / "meta")]
        projects = {stock}
        mounts = set()
        requested = self.request.get("layers", [])
        if not isinstance(requested, list) or len(requested) > 256:
            raise ValueError("layers must be an array of at most 256 layers")
        for layer in requested:
            if not isinstance(layer, dict) or layer.keys() - {"project", "mount", "subdir", "commit"}:
                raise ValueError("invalid layer")
            project = token(layer.get("project"), PROJECT, "layer project")
            mount = token(layer.get("mount"), TOKEN, "layer mount")
            if mount in mounts or project in projects:
                raise ValueError("duplicate layer project or mount")
            if "commit" in layer:
                token(layer["commit"], COMMIT, "layer commit")
            projects.add(project)
            mounts.add(mount)
            root = OBS / "layers" / mount
            path = root / layer_subdir(layer.get("subdir", "."))
            if root.resolve() != root or not path.resolve().is_relative_to(root) \
                    or not (path / "conf/layer.conf").resolve().is_relative_to(root):
                raise ValueError(f"layer path escapes mount: {mount}")
            if not (path / "conf/layer.conf").is_file():
                raise ValueError(f"layer.conf is missing: {mount}")
            layers.append((project, root, path))
        return layers

    def _managed(self, cache):
        jobs = self.request.get("jobs", 1)
        if type(jobs) is not int or jobs < 1:
            raise ValueError("jobs must be a positive integer")
        parse_cache = (OBS / "parse-cache" / self.bitbake_commit
                       if cache.get("parse") else self.top / "parse-cache")
        managed = {
            "BBLAYERS": " ".join(str(path) for _, _, path in self.layers),
            "MACHINE": token(self.request.get("machine"), TOKEN, "MACHINE"),
            "DISTRO": token(self.request.get("distro", "nodistro"), TOKEN, "DISTRO"),
            "TOPDIR": str(self.top),
            "TMPDIR": str(self.tmp),
            "CACHE": str(parse_cache),
            "PERSISTENT_DIR": str(self.top / "cache"),
            "DL_DIR": str(self.dl),
            "SSTATE_DIR": str(self.top / "sstate-cache"),
            "SSTATE_MIRRORS": (f"file://.* file://{SSTATE_MIRROR}/PATH;downloadfilename=PATH"
                              if self.mode in ("plan", "build") else ""),
            "SSTATE_MIRROR_ALLOW_NETWORK": "0",
            "BB_NO_NETWORK": "1" if self.mode in ("plan", "build") else "0",
            "BB_CHECK_SSL_CERTS": "1",
            "CONNECTIVITY_CHECK_URIS": "",
            "BB_STRICT_CHECKSUM": "1",
            "BB_GENERATE_MIRROR_TARBALLS": "1",
            "BB_DANGLINGAPPENDS_WARNONLY": "0",
            "BB_SIGNATURE_HANDLER": "OEEquivHash",
            "BB_HASHSERVE": "auto",
            "PRSERV_HOST": "localhost:0" if self.mode in ("plan", "build") else "",
            "PRSERV_LOCKDOWN": "",
            "SOURCE_MIRROR_URL": f"file://{self.mirror}",
            "UNINATIVE_URL": "https://downloads.yoctoproject.org/releases/uninative/${UNINATIVE_VERSION}/",
            "BB_NUMBER_THREADS": str(min(jobs, 32)),
            "BB_NUMBER_PARSE_THREADS": str(min(jobs, 32)),
            "PARALLEL_MAKE": f"-j {min(jobs, 16)}",
        }
        if self.mode in ONLINE_MODES:
            managed.update(FETCHCMD_wget=FETCHCMD_WGET, FETCHCMD_git=FETCHCMD_GIT)
        return managed

    def write_configuration(self):
        # `local.conf` must establish MACHINE/DISTRO before their includes in
        # bitbake.conf. The managed file is also post-read, after those includes.
        confdir = self.conf.parent
        confdir.mkdir()
        bblayers = self.expected["BBLAYERS"]
        (confdir / "bblayers.conf").write_text(
            f'LCONF_VERSION = "7"\nBBPATH = "{self.top}"\nBBFILES ?= ""\nBBLAYERS = "{bblayers}"\n',
            encoding="utf-8",
        )
        early = ("MACHINE", "DISTRO", "TOPDIR", "TMPDIR", "DL_DIR", "SSTATE_DIR")
        (confdir / "local.conf").write_text(
            self.user_conf + "\n" + "".join(f'{key} = "{self.expected[key]}"\n' for key in early),
            encoding="utf-8",
        )
        classes = confdir / "classes"
        classes.mkdir()
        (classes / "ubs-source-urls.bbclass").write_text(
            'addhandler ubs_validate_source_urls\n'
            'ubs_validate_source_urls[eventmask] = "bb.event.ConfigParsed '
            'bb.event.RecipePostKeyExpansion bb.event.RecipeParsed bb.build.TaskStarted"\n'
            'python ubs_validate_source_urls() {\n'
            '    import sys\n'
            '    if isinstance(e, bb.build.TaskStarted) and e.taskname != "do_fetch":\n'
            '        return\n'
            f'    runner = {str(Path(__file__).resolve().parent)!r}\n'
            '    if runner not in sys.path:\n'
            '        sys.path.insert(0, runner)\n'
            '    from source_transport import TransportError, validate_metadata_urls\n'
            '    try:\n'
            '        validate_metadata_urls(d)\n'
            '        if isinstance(e, (bb.event.RecipePostKeyExpansion, bb.event.RecipeParsed)):\n'
            '            local = d.createCopy()\n'
            '            local.setVar("OVERRIDES", "task-fetch:" + d.getVar("OVERRIDES", False))\n'
            '            validate_metadata_urls(local)\n'
            '    except TransportError as error:\n'
            '        bb.fatal(str(error))\n'
            '}\n',
            encoding="utf-8",
        )
        managed = ['require conf/distro/include/yocto-uninative.inc',
                   f'BBPATH:prepend = "{confdir}:"',
                   'INHERIT += "own-mirrors uninative create-spdx ubs-source-urls"']
        if self.mode in ONLINE_MODES:
            managed += ['PREMIRRORS:prepend = "http://.*/.* https://HOST/PATH "']
        managed += [f'{k} = "{v}"' for k, v in self.expected.items()]
        managed += ['BB_HASHSERVE_UPSTREAM = ""', 'BB_HASHSERVE_USERNAME = ""',
                    'BB_HASHSERVE_PASSWORD = ""']
        if self.mode in ("plan", "build"):
            # The sandbox has no external routes. Allow packagedata to reach
            # the private PR server without making the endpoint part of signatures.
            managed += ['do_packagedata[network] = "1"',
                        'PRSERV_HOST[vardepvalue] = "localhost:0"']
        managed += [f'SRCREV:pn-{pn} = "{rev}"'
                    for pn, rev in sorted(self.request.get("revisions", {}).items())]
        self.conf.write_text("\n".join(managed) + "\n", encoding="utf-8")

    def validate(self, data, recipe=False):
        revisions = self.request.get("revisions", {}) if self.mode != "resolve" else {}
        validate_datastore(data, self.expected, self.top, revisions, recipe=recipe)

    def _prepare_environment(self):
        if os.geteuid() == 0:
            raise RuntimeError("the runner must not run as root")
        check_workspace(self.top, podman=os.environ.get("UBS_PODMAN_WORKSPACE") == "1",
                        kubernetes=os.environ.get("UBS_KUBERNETES_WORKSPACE") == "1")
        if any(os.path.lexists(path) for path in
               (self.tmp, self.dl, self.conf.parent, Path(self.expected["PERSISTENT_DIR"]))):
            raise RuntimeError("BitBake needs a fresh work directory")
        if not readonly_mount(self.mirror):
            raise RuntimeError("mount the download mirror read-only at /ubs/downloads")
        check_source_auth(self.mode)
        if mount_type(SSTATE_MIRROR) and not os.statvfs(SSTATE_MIRROR).f_flag & os.ST_RDONLY:
            raise RuntimeError("sstate mirror must be mounted read-only")
        source = bitbake_source(OBS / "bitbake", self.bitbake_commit)
        self.bindir = source / "bin"
        if self.request.get("cache", {}).get("parse") and not (OBS / "parse-cache").is_dir():
            raise RuntimeError("parse cache directory is missing")
        home = self.top / "home"
        home.mkdir(exist_ok=True)
        self.dl.mkdir()
        env = {"PATH": f"{self.bindir}:{TOOL / 'oe-core/scripts'}:/usr/bin:/bin",
               "HOME": str(home), "USER": "ubs", "LOGNAME": "ubs",
               "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", "TZ": "UTC",
               "PYTHONDONTWRITEBYTECODE": "1", "PYTHONUNBUFFERED": "1"}
        os.environ.clear()
        os.environ.update(env)
        os.chdir(self.top)
        sys.path.insert(0, str(source / "lib"))
        from bb import __version__

        if tuple(__version__.split(".")[:2]) != ("2", "8"):
            raise ValueError("BitBake snapshot is not compatible with scarthgap")
        self.adapter = importlib.import_module("adapters.scarthgap")

    @contextlib.contextmanager
    def activate(self):
        with contextlib.ExitStack() as stack:
            with Phase("buildroot_init", "yocto-runner", "Configure the BitBake workspace"):
                self._prepare_environment()
                if self.mode in ("plan", "build"):
                    from job_cache import JobCache

                    cache = JobCache(self.top, Path(self.expected["PERSISTENT_DIR"]), self.mode)
                    self.expected["PRSERV_HOST"] = stack.enter_context(cache.activate())
                self.write_configuration()
            yield self
        if self.mode == "build":
            cache.write_delta()

    @contextlib.contextmanager
    def tinfoil(self, config_only=False, *, extra_conf=()):
        from bb.tinfoil import Tinfoil, TinfoilConfigParameters

        params = TinfoilConfigParameters(config_only, postfile=[str(self.conf), *map(str, extra_conf)])
        with Tinfoil() as handle:
            handle.prepare(config_only=config_only, config_params=params)
            self.validate(handle.config_data)
            yield handle

    def run(self, *args, extra_conf=(), on_output=None):
        config = [arg for path in (self.conf, *extra_conf) for arg in ("-R", str(path))]
        command = [str(self.bindir / "bitbake"), *config, *args]
        if on_output is None:
            return subprocess.run(command, stdin=subprocess.DEVNULL,
                                  stdout=sys.stderr, stderr=subprocess.STDOUT)
        with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as process:
            while line := process.stdout.readline(65536):
                sys.stderr.buffer.write(line)
                on_output(line)
            return subprocess.CompletedProcess(command, process.wait())
