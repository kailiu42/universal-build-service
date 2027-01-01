# SPDX-License-Identifier: GPL-2.0-only
"""Import job-scoped cache evidence into the pinned native BitBake services."""

import asyncio
from contextlib import closing, contextmanager
from datetime import datetime, timedelta
import json
import logging
import re
import sqlite3


HASH = re.compile(r"[0-9a-f]{64}")
METHOD = re.compile(r"[A-Za-z0-9_+][A-Za-z0-9_.+-]*")


def _text(value):
    return isinstance(value, str) and 0 < len(value) <= 4096 and not any(
        ord(c) < 32 or 127 <= ord(c) < 160 for c in value
    )


def _series(entry):
    return entry["version"], entry["pkgarch"]


def read_seed(path):
    try:
        with path.open(encoding="utf-8") as stream:
            seed = json.load(stream)
    except FileNotFoundError:
        return [], None
    if (not isinstance(seed, dict) or type(seed.get("schema_version")) is not int
            or seed["schema_version"] != 1 or seed.keys() - {"schema_version", "hashes", "pr"}
            or not isinstance(seed.get("hashes"), list)):
        raise ValueError("invalid cache seed")
    bindings = {}
    for entry in seed["hashes"]:
        if (not isinstance(entry, dict) or entry.keys() - {"method", "taskhash", "unihash", "outhash"}
                or not all(isinstance(entry.get(field), str) and pattern.fullmatch(entry[field])
                           for field, pattern in (("method", METHOD), ("taskhash", HASH), ("unihash", HASH)))
                or ("outhash" in entry and entry["outhash"] is not None
                    and not (isinstance(entry["outhash"], str) and HASH.fullmatch(entry["outhash"])))):
            raise ValueError("invalid hash cache seed entry")
        if bindings.setdefault((entry["method"], entry["taskhash"]), entry["unihash"]) != entry["unihash"]:
            raise ValueError("conflicting cache seed bindings")
    pr = seed.get("pr")
    if pr is None:
        return seed["hashes"], None
    if not isinstance(pr, list):
        raise ValueError("invalid PR cache seed")
    current = {}
    for entry in pr:
        if (not isinstance(entry, dict) or entry.keys() != {"version", "pkgarch", "current"}
                or not all(_text(field) for field in _series(entry))):
            raise ValueError("invalid PR cache seed entry")
        revision = entry["current"]
        if revision is not None and (
            not isinstance(revision, dict) or revision.keys() != {"checksum", "value"}
            or not _text(revision["checksum"]) or type(revision["value"]) is not int
            or not 0 <= revision["value"] <= 2**63 - 1
        ):
            raise ValueError("invalid PR cache seed revision")
        key = _series(entry)
        if key in current:
            raise ValueError("duplicate PR cache seed series")
        current[key] = revision
    return seed["hashes"], current


async def _initialize_hash_db(path, hashes):
    from hashserv.sqlite import DatabaseEngine

    engine = DatabaseEngine(str(path), sync=True)
    await engine.create()
    async with engine.connect(logging.getLogger(__name__)) as db:
        for index, entry in enumerate(hashes):
            await db.insert_unihash(entry["method"], entry["taskhash"], entry["unihash"])
            if entry.get("outhash") is not None:
                # Seed order is the order of canonical reports, before any new ones.
                created = datetime(1970, 1, 1) + timedelta(microseconds=index)
                await db.insert_outhash(entry | {"created": created.isoformat(sep=" ")})


def _record_hash_insertions(path):
    with closing(sqlite3.connect(path)) as db:
        db.executescript("""
            CREATE TABLE ubs_hash_insertions (kind TEXT NOT NULL, row_id INTEGER NOT NULL);
            CREATE TRIGGER ubs_unihash_inserted AFTER INSERT ON unihashes_v3 BEGIN
                INSERT INTO ubs_hash_insertions VALUES ('equivalence', new.id);
            END;
            CREATE TRIGGER ubs_outhash_inserted AFTER INSERT ON outhashes_v2 BEGIN
                INSERT INTO ubs_hash_insertions VALUES ('output', new.id);
            END;
        """)


def hash_delta(path):
    with closing(sqlite3.connect(path)) as db:
        db.row_factory = sqlite3.Row
        for row in db.execute("""
            SELECT log.kind, COALESCE(eq.method, result.method) AS method,
                   COALESCE(eq.taskhash, result.taskhash) AS taskhash,
                   COALESCE(eq.unihash, result.unihash) AS unihash, out.outhash
              FROM ubs_hash_insertions log
              LEFT JOIN unihashes_v3 eq ON log.kind = 'equivalence' AND eq.id = log.row_id
              LEFT JOIN outhashes_v2 out ON log.kind = 'output' AND out.id = log.row_id
              LEFT JOIN unihashes_v3 result ON result.method = out.method AND result.taskhash = out.taskhash
             WHERE coalesce(eq.unihash, result.unihash) IS NOT NULL
             ORDER BY log.rowid
        """):
            entry = dict(row)
            if entry["outhash"] is None:
                del entry["outhash"]
            else:
                entry["source"] = None
            yield entry


@contextmanager
def _private_feed_pr(cache_dir, current, receipt):
    from bb.asyncrpc import InvokeError
    from prserv.db import PRData
    from prserv.serv import PRServer, PRServerClient

    path = str(cache_dir / "prserv.sqlite3")
    database = PRData(path)
    with closing(database.connection) as db:
        table = database["PRMAIN"]
        for (version, pkgarch), entry in current.items():
            if entry is not None:
                table.importone(version, pkgarch, entry["checksum"], entry["value"])
        db.commit()

    class Client(PRServerClient):
        def __init__(self, sock, server):
            super().__init__(sock, server)
            # Only the initial trusted snapshot can import rows.
            del self.handlers["import-one"]

        async def handle_get_pr(self, request):
            key = _series(request)
            if key not in current:
                raise InvokeError("PR series was not staged for this job")
            expected = current[key]
            result = await super().handle_get_pr(request)
            if result is not None:
                revision = {"checksum": request["checksum"], "value": result["value"]}
                append = revision if revision != expected else None
                entry = {"version": key[0], "pkgarch": key[1], "expected": expected, "append": append}
                # The native server dispatches these requests serially up to this
                # point; keep each allocation and reused observation in order.
                with receipt.open("a", encoding="utf-8") as stream:
                    stream.write(json.dumps(entry, separators=(",", ":")) + "\n")
                current[key] = revision
            return result

    class Server(PRServer):
        def accept_client(self, sock):
            return Client(sock, self)

    receipt.touch(exist_ok=False)
    server = Server(path)
    server.start_tcp_server("127.0.0.1", 0)
    process = server.serve_as_process(log_level=logging.WARNING)
    try:
        if not server.address:
            raise RuntimeError("cannot start job-local PR service")
        yield server.address
        if not process.is_alive():
            raise RuntimeError("job-local PR service stopped")
    finally:
        if process.is_alive():
            process.terminate()
        process.join(timeout=5)
        if process.is_alive():
            process.kill()
            process.join()


class JobCache:
    def __init__(self, workspace, cache_dir, mode):
        self.workspace = workspace
        self.cache_dir = cache_dir
        self.mode = mode
        self.hash_db = self.cache_dir / "hashserv.db"
        self.pr_receipt = self.cache_dir / "ubs-pr.jsonl"

    @contextmanager
    def activate(self):
        hashes, pr = read_seed(self.workspace / "cache-seed.json")
        self.cache_dir.mkdir()
        if hashes or self.mode == "build":
            asyncio.run(_initialize_hash_db(self.hash_db, hashes))
        if self.mode == "build":
            _record_hash_insertions(self.hash_db)
            if pr is not None:
                with _private_feed_pr(self.cache_dir, pr, self.pr_receipt) as endpoint:
                    yield endpoint
                return
        # Plan and hash-only builds keep PR active for consistent signatures.
        yield "localhost:0"

    def write_delta(self):
        pr = []
        if self.pr_receipt.is_file():
            with self.pr_receipt.open(encoding="utf-8") as stream:
                pr.extend(map(json.loads, stream))
        output = self.workspace / "cache-delta.json"
        with output.open("x", encoding="utf-8") as stream:
            json.dump({"hashes": list(hash_delta(self.hash_db)), "pr": pr},
                      stream, separators=(",", ":"))
