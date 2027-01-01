# SPDX-License-Identifier: GPL-2.0-only
"""HTTPS download command for BitBake's native wget fetcher."""

import argparse
from dataclasses import dataclass, field
import http.client
import ipaddress
import json
import os
from pathlib import Path
import re
import shutil
import ssl
import stat
import subprocess
import sys
import tempfile
from urllib.parse import urljoin, urlsplit


AUTH_DIR = Path("/ubs/source-auth")
SYSTEM_CA = "/etc/ssl/certs/ca-certificates.crt"
MAX_GRANTS_BYTES = 256 * 1024
MAX_REDIRECTS = 10
REDIRECTS = {301, 302, 303, 307, 308}
DNS_LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?")
AUTHORIZATION = re.compile(r"(?:Basic|Bearer) [A-Za-z0-9._~+/-]+=*")
UNRESERVED = frozenset(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
ESCAPE = re.compile(r"%([0-9a-fA-F]{2})|%")


class TransportError(ValueError):
    """Messages are safe for BitBake to log; never include request data."""


def _host(value):
    if not isinstance(value, str) or not value.isascii():
        raise TransportError("invalid HTTPS host")
    value = value.lower()
    try:
        if "%" not in value:
            return ipaddress.ip_address(value).compressed
    except ValueError:
        pass
    if len(value) > 253 or not all(DNS_LABEL.fullmatch(label) for label in value.split(".")):
        raise TransportError("invalid HTTPS host")
    return value


def _clean_url_chars(value):
    if not value or any(not 0x21 <= ord(char) <= 0x7e or char == "\\" for char in value):
        raise TransportError("invalid HTTPS URL")


def _path(value):
    value = value or "/"
    if not value.startswith("/") or "//" in value or any(c in value for c in ";?#"):
        raise TransportError("ambiguous HTTPS path")

    def escape(match):
        code = match[1]
        if code is None:
            raise TransportError("ambiguous HTTPS path")
        byte = int(code, 16)
        if byte < 0x20 or byte in b"/\\%;?#\x7f":
            raise TransportError("ambiguous HTTPS path")
        if byte in UNRESERVED:
            return chr(byte)
        return "%" + code.upper()

    value = ESCAPE.sub(escape, value)
    if any(segment in (".", "..") for segment in value.split("/")):
        raise TransportError("ambiguous HTTPS path")
    return value


def _within(path, prefix):
    return prefix == "/" or path == prefix or path.startswith(prefix + "/")


@dataclass(frozen=True)
class Target:
    host: str
    port: int
    path: str
    request_target: str = field(repr=False)

    @property
    def origin(self):
        return self.host, self.port

    @property
    def url(self):
        host = f"[{self.host}]" if ":" in self.host else self.host
        return f"https://{host}:{self.port}{self.path}"


@dataclass(frozen=True)
class Grant:
    path_prefix: str
    authorization: str = field(repr=False)


def parse_https_url(url):
    _clean_url_chars(url)
    try:
        parts = urlsplit(url)
        if parts.scheme != "https" or not parts.netloc:
            raise TransportError("source URL must use HTTPS")
        if "@" in parts.netloc:
            raise TransportError("source URL must not contain userinfo")
        host, port = _host(parts.hostname), parts.port
        # Reject syntax that urlsplit accepts but discards, such as
        # "[::1]suffix" or an explicitly empty port.
        hostname = parts.hostname
        authority = f"[{hostname}]" if ":" in hostname else hostname
        raw_authority = parts.netloc.lower()
        if raw_authority != authority and (
            port is None or not raw_authority.startswith(authority + ":")
        ):
            raise TransportError("invalid HTTPS authority")
        if port == 0:
            raise TransportError("invalid HTTPS port")
    except TransportError:
        raise
    except ValueError:
        raise TransportError("invalid HTTPS URL") from None

    path = _path(parts.path)
    request_target = parts.path or "/"
    if parts.query:
        request_target += "?" + parts.query
    return Target(host, 443 if port is None else port, path, request_target)


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise TransportError("duplicate source grant field")
        result[key] = value
    return result


def load_grants(directory=AUTH_DIR):
    """Load only the bounded, private file provided by the worker."""
    file = directory / "grants.json"
    try:
        fd = os.open(file, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return {}
    except OSError:
        raise TransportError("cannot open source grants") from None
    try:
        with os.fdopen(fd, "rb") as stream:
            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                raise TransportError("source grants must be a regular file")
            data = stream.read(MAX_GRANTS_BYTES + 1)
        if len(data) > MAX_GRANTS_BYTES:
            raise TransportError("source grants exceed 256 KiB")
        entries = json.loads(data.decode("utf-8"), object_pairs_hook=_unique_object)
    except TransportError:
        raise
    except (OSError, ValueError, RecursionError):
        raise TransportError("invalid source grants") from None
    if not isinstance(entries, list):
        raise TransportError("source grants must be an array")
    grants = {}
    for entry in entries:
        if not isinstance(entry, dict) or entry.keys() != {
            "host", "port", "path_prefix", "authorization",
        }:
            raise TransportError("invalid source grant")
        origin = _host(entry["host"]), entry["port"]
        prefix, authorization = entry["path_prefix"], entry["authorization"]
        if (type(origin[1]) is not int or not 1 <= origin[1] <= 65535
                or not isinstance(prefix, str) or not isinstance(authorization, str)
                or not AUTHORIZATION.fullmatch(authorization)):
            raise TransportError("invalid source grant")
        _clean_url_chars(prefix)
        prefix = _path(prefix).rstrip("/") or "/"
        scoped = grants.setdefault(origin, {})
        if prefix in scoped:
            raise TransportError("conflicting source grants")
        scoped[prefix] = Grant(prefix, authorization)
    return {origin: sorted(scoped.values(), key=lambda grant: -len(grant.path_prefix))
            for origin, scoped in grants.items()}


def _redirect(url, locations, target, grant):
    if len(locations) != 1:
        raise TransportError("missing or ambiguous HTTPS redirect location")
    location = locations[0]
    try:
        _clean_url_chars(location)
        parts = urlsplit(location)
        if (parts.scheme and (parts.scheme != "https" or not parts.netloc)
                or location.startswith("///")):
            raise TransportError("unsafe HTTPS redirect")
        if parts.path:
            _path(parts.path if parts.path.startswith("/") else "/" + parts.path)
        resolved = urljoin(url, location)
        next_target = parse_https_url(resolved)
    except (TransportError, ValueError):
        raise TransportError("unsafe HTTPS redirect") from None
    if grant and (next_target.origin != target.origin
                  or not _within(next_target.path, grant.path_prefix)):
        raise TransportError("HTTPS redirect leaves authorization scope")
    return resolved, next_target


def _save(response, output):
    # BitBake owns the .tmp name, locks, checksum validation and final rename.
    # Restart incomplete downloads rather than append bytes across requests.
    fd, temporary = tempfile.mkstemp(dir=Path(output).parent, suffix=".tmp")
    try:
        with os.fdopen(fd, "wb") as stream:
            shutil.copyfileobj(response, stream, length=128 * 1024)
            if response.length:
                raise TransportError("incomplete HTTPS response")
        os.replace(temporary, output)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def _grant_for(target, grants):
    return next((grant for grant in grants.get(target.origin, ())
                 if _within(target.path, grant.path_prefix)), None)


def download(url, output, grants):
    target = parse_https_url(url)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cafile=SYSTEM_CA)
    for hop in range(MAX_REDIRECTS + 1):
        grant = _grant_for(target, grants)
        headers = {"Connection": "close"}
        if grant:
            headers["Authorization"] = grant.authorization
        # Direct TLS follows deployment egress rules. No proxy, automatic
        # redirects, authentication negotiation, or cookie state.
        connection = http.client.HTTPSConnection(target.host, target.port,
                                                 context=context, timeout=100)
        try:
            connection.request("GET", target.request_target, headers=headers)
            with connection.getresponse() as response:
                if response.status == 200:
                    _save(response, output)
                    return
                if response.status not in REDIRECTS:
                    suffix = " Not Found" if response.status == 404 else ""
                    raise TransportError(f"HTTP {response.status}{suffix}")
                if hop == MAX_REDIRECTS:
                    raise TransportError("too many HTTPS redirects")
                url, target = _redirect(url, response.headers.get_all("Location", []), target, grant)
        finally:
            connection.close()


def reject_url_credentials(url, variable):
    """Check before handing the metadata to BitBake's diagnostic formatters."""
    base, *params = url.split(";")
    scheme, _, location = base.partition("://")
    if scheme.lower() == "file":
        # BitBake file:// uses this component as a local filename, not an authority.
        return
    authority = location.partition("/")[0]
    if "@" in authority or any(param.partition("=")[0] in {"user", "pswd"}
                               for param in params):
        raise TransportError(f"{variable} must not embed URL credentials")


def validate_metadata_urls(d):
    def check(variable, value):
        urls = (value or "").replace("\\n", " ").split()
        for url in urls:
            reject_url_credentials(url, variable)

    for variable in ("SRC_URI", "PREMIRRORS", "MIRRORS"):
        raw = d.getVar(variable, False)
        check(variable, raw)
        if raw is None:
            continue
        expanded = d.getVar(variable)
        if expanded != raw:
            check(variable, expanded)


def _git_config(url, grant):
    # Double quotes are valid in metadata paths but not in a Git subsection
    # name without quoting. Authorization was validated as a single token.
    section = url.replace('"', '\\"')
    return (
        f'[http "{section}"]\n'
        '    followRedirects = false\n'
        '    sslVerify = true\n'
        f'    sslCAInfo = {SYSTEM_CA}\n'
        '    proxy = ""\n'
        '    extraHeader = ""\n'
        f'    extraHeader = Authorization: {grant.authorization}\n'
        '[credential]\n'
        '    helper = ""\n'
    ).encode("ascii")


def git_fetch(args, target, grant):
    # Only the selected HTTPS operation receives this config. It lives in an
    # anonymous in-memory file, including for Git's remote-https subprocess.
    git = ("/usr/bin/git", "-c", "gc.autoDetach=false", "-c", "core.pager=cat",
           "-c", "safe.bareRepository=all")
    if grant is None:
        return subprocess.call((*git, *args))
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("GIT_CONFIG", "GIT_TRACE", "GIT_SSL"))
           and not key.lower().endswith("_proxy")
           and key not in ("GIT_CURL_VERBOSE", "GIT_ASKPASS", "SSH_ASKPASS")}
    with os.fdopen(os.memfd_create("ubs-git-config", os.MFD_CLOEXEC), "w+b") as config:
        config.write(_git_config(target.url, grant))
        config.seek(0)
        config_path = f"/proc/self/fd/{config.fileno()}"
        env.update(
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_TERMINAL_PROMPT="0",
            GIT_ALLOW_PROTOCOL="https",
        )
        # Remote diagnostics can reflect Authorization. Only ls-remote's
        # stdout is part of the native fetcher protocol; other output is unused.
        refs = args[0] == "ls-remote"
        result = subprocess.run(
            # Read after repository config; a restored mirror must not
            # override an equally specific HTTPS scope or stack its headers.
            (*git, "-c", "http.followRedirects=false", "-c", "http.sslVerify=true",
             "-c", f"include.path={config_path}", *args),
            env=env, pass_fds=(config.fileno(),), stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if refs else subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
    if result.returncode:
        raise TransportError("authenticated Git HTTPS operation failed")
    if refs:
        sys.stdout.buffer.write(result.stdout)
    return 0


def git_main(args):
    try:
        if args and args[0] in {"clone", "fetch", "ls-remote"}:
            urls = [arg for arg in args[1:] if arg.lower().startswith("https://")]
            if len(urls) > 1:
                raise TransportError("ambiguous native Git HTTPS command")
            if urls:
                target = parse_https_url(urls[0])
                grant = _grant_for(target, load_grants(AUTH_DIR))
                return git_fetch(args, target, grant)
        return git_fetch(args, None, None)
    except (TransportError, OSError):
        print("source fetch: Git HTTPS operation failed", file=sys.stderr)
        return 1


class _Arguments(argparse.ArgumentParser):
    def error(self, *args):
        raise TransportError("unsupported BitBake download command arguments")


def main():
    parser = _Arguments(add_help=False, allow_abbrev=False)
    parser.add_argument("-O", required=True)
    parser.add_argument("-P")
    parser.add_argument("-c", action="store_true")
    parser.add_argument("-v", action="store_true")
    parser.add_argument("--progress", choices=("dot",))
    parser.add_argument("url")
    try:
        args = parser.parse_args()
        download(args.url, args.O, load_grants())
    except TransportError as exc:
        print(f"source download: {exc}", file=sys.stderr)
        return 1
    except (OSError, ValueError, http.client.HTTPException):
        # Exceptions may include remote-controlled response text or URLs.
        print("source download: HTTPS connection or response failed", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["--git"]:
        sys.exit(git_main(sys.argv[2:]))
    sys.exit(main())
