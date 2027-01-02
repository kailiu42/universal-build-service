#!/usr/bin/env python3
"""Drive isolated UBS scheduling experiments and assemble replay evidence."""

from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from urllib.error import HTTPError
from urllib.parse import quote, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener
from xml.etree import ElementTree as ET


PARTS = ("format", "version", "arch", "backend", "mode", "wave", "cache")
TOGGLES = (("project", False), ("project", True), ("package", False), ("package", True))
TRIGGERS = ("source", "dependency", "mixed", "manual",
            "commit_before_snapshot", "commit_after_snapshot")
TASK_BUDGET = (16 * 1024 - 16) * 1024
OUTPUT_EVENTS = {"artifact.transferred", "build.cancelled", "build.finished", "repo.finished"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(record, *keys):
    return {key: record[key] for key in keys}


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"),
                                     ensure_ascii=False).encode()).hexdigest()


def file_digest(path):
    with Path(path).open("rb") as data:
        h = hashlib.sha256()
        for chunk in iter(lambda: data.read(128 * 1024), b""):
            h.update(chunk)
        return h.hexdigest()


def only(records, description):
    records = list(records)
    require(len(records) == 1, f"expected one {description}, got {len(records)}")
    return records[0]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Lab:
    def __init__(self, fixtures):
        self.fixtures = fixtures
        self.hook = Path(os.environ["UBS_QA_CHECK_LAB"]) / "schedule-lab"
        self.timeout = int(os.environ.get("UBS_QA_SCHEDULE_TIMEOUT", "180"))
        require(self.timeout > 0, "schedule operation timeout must be positive")
        self.psql = os.environ.get("UBS_QA_SCHEDULE_PSQL", "psql")
        self.token = os.environ["UBS_QA_SCHEDULE_TOKEN"]
        self.http = build_opener(NoRedirect())

    def call(self, cell, op, **args):
        try:
            result = subprocess.run(
                [self.hook, op], input=json.dumps(dict(cell=cell, **args)),
                stdout=subprocess.PIPE, text=True, check=True, timeout=self.timeout,
            )
            return json.loads(result.stdout)
        except (subprocess.SubprocessError, ValueError) as error:
            raise RuntimeError(f"schedule lab operation {op} failed") from error

    def pg(self, cell, sql, **variables):
        cmd = [self.psql, "-XAtq", "-v", "ON_ERROR_STOP=1", "-v", f"cell={cell}"]
        for key, value in variables.items():
            cmd += ["-v", f"{key}={value}"]
        result = subprocess.run(cmd, input=sql, text=True, stdout=subprocess.PIPE,
                                check=True, timeout=self.timeout)
        return json.loads(result.stdout)

    def request(self, origin, method, uri, *, body=None, etag=None, ticket=None):
        url = urlsplit(origin)
        require(url.scheme in ("http", "https") and url.hostname and not url.username
                and not url.password and not url.path and not url.query and not url.fragment,
                "require a bare isolated API origin")
        headers = {"Authorization": f"Bearer {self.token}"}
        if body is not None:
            headers["Content-Type"] = "application/xml"
        if etag is not None:
            headers["If-Match"] = etag
        if ticket is not None:
            headers["X-UBS-QA-Trace"] = ticket
        try:
            response = self.http.open(Request(origin + uri, body, headers, method=method),
                                      timeout=self.timeout)
        except HTTPError as error:
            response = error
        with response:
            data = response.read(4 * 1024 * 1024 + 1)
            require(len(data) <= 4 * 1024 * 1024, "oversized schedule HTTP response")
            return response.code, data.decode(), response.headers.get("ETag")


class Cell:
    def __init__(self, lab, executor, cell, revision):
        self.lab = lab
        self.executor = executor
        self.cell = cell
        self.id = "--".join(cell[key] for key in PARTS)
        self.yocto = cell["format"] == "yocto"
        self.revision = revision
        self.case = "setup"
        self.serial = 0
        self.sql = (lab.fixtures / "schedule.sql").read_text()

    def hook(self, op, **args):
        return self.lab.call(self.id, op, case=self.case, **args)

    def mutate(self, action, **args):
        return self.hook("mutate", action=action, **args)

    def arm(self, point, **args):
        return self.hook("arm", point=point, **args)["gate"]

    def release(self, gate):
        self.hook("release", gate=gate)

    def wait(self, point, **args):
        return self.hook("wait", point=point, **args)

    def pg(self, sql, **variables):
        return self.lab.pg(self.id, sql, **variables)

    def db(self):
        return self.pg(
            self.sql, **fields(self.target, "project", "repository", "dependency_project"),
            consumer_layer=self.target["consumer_layer"] or "", arch=self.cell["arch"],
            event_floor=self.floor,
        )

    def job_row(self, job):
        return only((row for row in self.db()["jobs"] if row["id"] == job), f"durable job {job}")

    def origin(self):
        return self.hook("access")["api"]

    def rules_uri(self, scope):
        base = "/source/" + quote(self.target["project"], safe="")
        package = quote(self.target["package"], safe="")
        if scope == "project":
            return base + "/_meta"
        return base + f"/{package}/_meta"

    def rules(self, scope):
        status, body, etag = self.lab.request(self.origin(), "GET", self.rules_uri(scope))
        require(status == 200, f"GET {scope} metadata HTTP {status}")
        return body, etag

    def start_write(self, scope, enabled):
        before, etag = self.rules(scope)
        require(etag, f"GET {scope} metadata did not return an ETag for conditional write")
        document = ET.fromstring(before)
        section = document.find("check")
        if section is None:
            if enabled is None:
                return None
            section = ET.SubElement(document, "check")
        else:
            require(all(flag.tag in ("enable", "disable") and not flag.attrib
                        for flag in section), "fixture has non-global check rules")
            flag = None if enabled is None else ("enable" if enabled else "disable")
            if [node.tag for node in section] == ([] if flag is None else [flag]):
                return None
            section.clear()
        if enabled is not None:
            ET.SubElement(section, "enable" if enabled else "disable")
        if enabled is None:
            document.remove(section)
        body = ET.tostring(document, encoding="utf-8")
        self.serial += 1
        ticket = f"write-{self.serial}"
        request = self.executor.submit(self.lab.request, self.origin(), "PUT",
                                       self.rules_uri(scope), body=body, etag=etag, ticket=ticket)
        return ticket, request, before

    def event(self, cursor):
        trace = self.wait("event_consumed", cursor=cursor)
        raw = self.db()
        event = only((record for record in raw["events"] if record["cursor"] == cursor),
                     f"outbox event {cursor}")
        consumer = only((r for r in raw["consumers"] if r["name"] == trace["consumer"]),
                        "scheduler consumer")
        require(tuple(trace["cursor_after"]) <= (int(consumer["last_tx_id"]), consumer["last_id"]),
                "event trace is ahead of the durable cursor")
        return dict(**fields(event, "cursor", "version", "kind", "payload"),
                    **fields(trace, "observed", "consumer", "cursor_before",
                             "cursor_after", "consumed"))

    def write_commit(self, scope, pending):
        ticket, request, before = pending
        status, _, _ = request.result(timeout=self.lab.timeout)
        require(200 <= status < 300, f"{scope} check write HTTP {status}")
        commit = self.wait("write_committed", ticket=ticket)
        after, _ = self.rules(scope)
        kind = "project.changed" if scope == "project" else "source.changed"
        cursor = only(
            (e["cursor"] for e in self.db()["events"]
             if e["cursor"][0] == commit["tx_id"] and e["kind"] == kind
             and e["payload"]["project"] == self.target["project"]
             and e["payload"]["change"] == "meta"
             and (scope == "project" or e["payload"]["package"] == self.target["package"])),
            f"metadata event for {ticket}",
        )
        return dict(scope=scope, begin=commit["began"], committed=commit["committed"],
                    write_tx_id=commit["tx_id"], rules_before=before, rules_after=after), cursor

    def write_barriers(self, change, cursor, enabled):
        event = self.event(cursor)
        quick, full = ("retained_plan", "full_reconcile") if self.yocto else ("quick", "full")
        fast = self.wait("evaluation", branch=quick, cursor=cursor)
        # A lab probe may clear only the quick cache and wake without rebuilding.
        self.mutate("wake_full_evaluation", cursor=cursor, epoch=fast["epoch"])
        slow = self.wait("evaluation", branch=full, cursor=cursor, epoch=fast["epoch"])
        keys = ("started", "completed", "repository_id", "epoch", "branch", "trace")
        return dict(**change, enabled=enabled, event=event,
                    quick=fields(fast, *keys), full=fields(slow, *keys))

    def write(self, scope, enabled, *, required=True):
        with_write = self.start_write(scope, enabled)
        if with_write is None:
            require(not required, f"{scope} check policy was already at the requested value")
            return
        return self.write_barriers(*self.write_commit(scope, with_write), enabled)

    def reset(self, scope, old):
        self.write("package" if scope == "project" else "project", None, required=False)
        self.write(scope, old, required=False)

    def rebuild(self):
        package = self.target["consumer_unit"] if self.yocto else self.target["package"]
        query = urlencode(dict(cmd="rebuild", package=package,
                              repository=self.target["repository"], arch=self.cell["arch"]))
        self.serial += 1
        ticket = f"rebuild-{self.serial}"
        status, _, _ = self.lab.request(
            self.origin(), "POST", f"/build/{quote(self.target['project'], safe='')}?{query}",
            ticket=ticket,
        )
        require(200 <= status < 300, f"manual rebuild HTTP {status}")
        return self.wait("rebuild_committed", ticket=ticket)["cursor"]

    def frozen(self, row):
        if not self.yocto:
            return dict(kind="ordinary", buildinfo=row["buildinfo"])
        task = row["task_spec"]
        closure = self.wait("task_closure", job_id=row["id"], plan_id=task["plan_id"])["units"]
        return dict(kind="yocto", task_spec=task, closure=sorted(closure))

    def project_row(self, row):
        return dict(**fields(row, "id", "attempt", "state", "lease_id"),
                    worker=row["worker_id"], cancel_requested=row["cancel_requested_at"] is not None,
                    frozen=self.frozen(row))

    def sample(self, job, expected):
        self.wait("job_state", job_id=job, state=expected)
        row = self.job_row(job)
        require(row["state"] == expected, f"job {job} left {expected} before DB capture")
        assignment = None
        if expected == "building":
            wire = self.wait("assignment", job_id=job, lease_id=row["lease_id"])
            policy = (fields(wire, "check_policy") if self.yocto
                      else fields(wire, "buildinfo"))
            assignment = dict(**fields(wire, "job_id", "attempt", "lease_id"),
                              policy=dict(kind="yocto" if self.yocto else "ordinary", **policy))
        return dict(observed=self.wait("stamp")["observed"],
                    row=self.project_row(row), assignment=assignment)

    def snapshot(self):
        settled = self.wait("published")
        raw = self.db()
        repository_id = raw["target"]["repository_id"]
        publication = raw["publication"]
        require(publication["state"] == "published", "publication not complete")
        downloads = self.hook("files", view="published", snapshot=publication["current_snapshot"])
        artifacts = {path: file_digest(local) for path, local in downloads["artifacts"].items()}
        served = {path: file_digest(local) for path, local in downloads["served"].items()}
        require(artifacts and served, "empty artifact or publication download")

        jobs = {row["id"] for row in raw["jobs"]}
        history = defaultdict(dict)
        cancelled = set()
        for group in ("job_history", "build_history", "yocto_history", "yocto_imports"):
            for row in raw[group]:
                history[row["job_id"]].setdefault(group, []).append(row)
        for row in raw["jobs"]:
            if row["state"] == "cancelled" or row["cancel_requested_at"] is not None:
                cancelled.add(row["id"])
        output_events = []
        for event in raw["events"]:
            if event["kind"] not in OUTPUT_EVENTS:
                continue
            payload = event["payload"]
            project = payload.get("project") or payload.get("target", {}).get("project")
            if project != self.target["project"]:
                continue
            output_events.append(event["cursor"])
            if event["kind"] == "build.cancelled":
                job = event["payload"]["job_id"]
                cancelled.add(job)
                history[job].setdefault("cancellation_events", []).append(event)
        for event in self.wait("cancellation_records")["records"]:
            job = event["job_id"]
            cancelled.add(job)
            history[job].setdefault("cancellation_trace", []).append(event)

        for group in ("build_meta", "success_meta"):
            for row in raw[group]:
                if row["meta"] is None:
                    stored = self.hook("files", view="build_meta", group=group,
                                       **fields(row, "package_name", "srcmd5", "meta_md5"))
                    row["stored_meta_sha256"] = file_digest(stored["path"])
        scheduling = {key: value for key, value in (raw["scheduler"] or {}).items()
                      if key not in ("checked_at", "updated_at")}
        require(self.yocto or scheduling, "no durable scheduler state")
        yocto = None
        if self.yocto:
            plan = raw["yocto_plan"]
            yocto = dict(plan_id=plan["id"], generation=plan["generation"],
                         plan_sha256=plan["blob_sha256"], successful_signatures={
                             r["unit"]: r["last_success_signature"] for r in raw["yocto_results"]
                             if r["last_success_signature"] is not None
                         })
            scheduling.update(target=raw["yocto_target"], results=raw["yocto_results"])
        state = dict(
            repository_id=repository_id, status=settled["status"],
            jobs=sorted(jobs | set(history)), history={job: digest(rows) for job, rows in history.items()},
            cancellations=sorted(cancelled), output_events=output_events, artifacts=artifacts,
            build_meta_sha256=digest([raw[k] for k in ("build_meta", "success_meta",
                                                      "yocto_results", "yocto_imports")]),
            scheduling_sha256=digest(scheduling), yocto=yocto,
            publication=dict(generation=publication["generation"], served_sha256=digest(served),
                             records_sha256=digest([publication, raw["yocto_published_plans"]])),
        )
        return dict(observed=self.wait("stamp")["observed"], state=state)

    def queued(self, cursor):
        return self.wait("enqueue_committed", cursors=[cursor])["job_id"]

    def connect_worker(self):
        session = self.mutate("connect_worker", identity="worker", revision=self.revision)["session"]
        require(session, "worker did not establish a session")
        ready = self.wait("worker_ready", session=session)
        require(ready["worker"] and ready["ready"] > 0,
                "worker session did not reach Ready")
        require(ready["revision"] == 6, "worker did not negotiate revision 6")
        if self.yocto:
            require("yocto" in ready["capabilities"],
                    "worker session is not eligible for Yocto")

    def disconnect(self, session):
        self.mutate("disconnect_worker", session=session)

    def expire(self, sample):
        row = sample["row"]
        self.mutate("expire_lease", job_id=row["id"], lease_id=row["lease_id"])
        self.wait("job_state", job_id=row["id"], state="scheduled")

    def zero(self):
        self.case = "zero"
        results = []
        for scope, enabled in TOGGLES:
            before = self.snapshot()
            write = self.write(scope, enabled)
            results.append(dict(before=before, write=write, after=self.snapshot()))
        return results

    def held(self, scope, enabled, state):
        self.case = f"held/{scope}/{enabled}/{state}"
        self.reset(scope, not enabled)
        self.mutate("block_dispatch")
        job = self.queued(self.rebuild())
        first = None
        hold = None
        if state != "queued":
            hold = self.arm("execution_after_start", job_id=job)
            self.mutate("allow_dispatch")
            self.wait("paused", gate=hold)
            if state == "retry":
                first = self.sample(job, "building")
                self.mutate("block_dispatch")
                self.disconnect(self.wait("assignment", job_id=job,
                                          lease_id=first["row"]["lease_id"])["session"])
                self.release(hold)
                self.expire(first)
                hold = None
        expected = "building" if state == "running" else "scheduled"
        before = self.sample(job, expected)
        write = self.write(scope, enabled)
        after = self.sample(job, expected)
        if hold is None:
            hold = self.arm("execution_after_start", job_id=job)
            if state == "retry":
                self.connect_worker()
            self.mutate("allow_dispatch")
            self.wait("paused", gate=hold)
        execution = self.sample(job, "building")
        self.release(hold)
        self.wait("published", job_id=job)
        return dict(write=write, state=state, before=before, after=after,
                    first_attempt=first, execution=execution)

    def inputs(self):
        files = self.hook("files", view="inputs")
        return dict(source_sha256=digest({name: file_digest(path)
                                        for name, path in files["source"].items()}),
                    dependency_sha256=digest({name: file_digest(path)
                                             for name, path in files["dependency"].items()}))

    def lock_observation(self, trace):
        record = self.pg("""
            BEGIN READ ONLY;
            SET LOCAL statement_timeout = '10s';
            SELECT json_build_object(
                'blocked', :'blocked'::integer,
                'blockers', pg_blocking_pids(:'blocked'::integer)
            );
            COMMIT;
        """, blocked=trace["writer_pid"])
        require(trace["enqueue_pid"] in record["blockers"], "writer not waiting on enqueue backend")
        return dict(**fields(trace, "observed", "blocked_write_tx_id", "blocking_enqueue_tx_id"),
                    database_record=json.dumps(dict(**record, trace=trace["trace"]), sort_keys=True))

    def trigger(self, scope, enabled, trigger):
        self.case = f"triggers/{scope}/{enabled}/{trigger}"
        self.reset(scope, not enabled)
        baseline = self.snapshot()
        inputs_before = self.inputs()
        self.mutate("block_dispatch")
        lock = None
        if trigger == "commit_before_snapshot":
            read = self.arm("enqueue_before_policy")
            cursors = [self.rebuild()]
            self.wait("paused", gate=read)
            pending = self.start_write(scope, enabled)
            change, write_cursor = self.write_commit(scope, pending)
            self.release(read)
        elif trigger == "commit_after_snapshot":
            # Start the real write transaction, but do not acquire locks that
            # could prevent enqueue from reaching its own snapshot.
            writer = self.arm("write_before_mutation")
            read = self.arm("enqueue_after_policy")
            pending = self.start_write(scope, enabled)
            self.wait("paused", gate=writer)
            cursors = [self.rebuild()]
            self.wait("paused", gate=read)
            self.release(writer)
            outcome = self.wait("write_commit_or_lock", ticket=pending[0], enqueue_gate=read)
            if outcome["outcome"] == "blocked":
                lock = self.lock_observation(outcome)
                self.release(read)
                change, write_cursor = self.write_commit(scope, pending)
            else:
                require(outcome["outcome"] == "committed", "unrecognized write outcome")
                change, write_cursor = self.write_commit(scope, pending)
                self.release(read)
        else:
            # Park target evaluation, not the consumer transaction: both input
            # notifications must be able to reach the scheduler before enqueue.
            mixed = self.arm("evaluation_before_mixed_inputs") if trigger == "mixed" else None
            pending = self.start_write(scope, enabled)
            change, write_cursor = self.write_commit(scope, pending)
            if mixed is None:
                write = self.write_barriers(change, write_cursor, enabled)
            cursors = []
            for role in ("source", "dependency"):
                if trigger in (role, "mixed"):
                    input_cursor = self.mutate("change_input", role=role)["cursor"]
                    cursors.append(input_cursor)
                    self.wait("input_installed", role=role, cursor=input_cursor)
            if trigger == "manual":
                cursors.append(self.rebuild())
            if mixed is not None:
                for input_cursor in cursors:
                    self.wait("event_consumed", cursor=input_cursor)
                self.release(mixed)
        enqueue = self.wait("enqueue_committed", cursors=cursors)
        job = enqueue["job_id"]
        row = self.project_row(self.job_row(job))
        events = [self.event(c) for c in cursors]
        if trigger in ("mixed", "commit_before_snapshot", "commit_after_snapshot"):
            write = self.write_barriers(change, write_cursor, enabled)
        inputs_after = self.inputs()
        hold = self.arm("execution_after_start", job_id=job)
        self.mutate("allow_dispatch")
        self.wait("paused", gate=hold)
        execution = self.sample(job, "building")
        self.release(hold)
        self.wait("published", job_id=job)
        return dict(write=write, trigger=trigger, events=events, baseline=baseline,
                    after=self.snapshot(), inputs_before=inputs_before, inputs_after=inputs_after,
                    enqueue=dict(**fields(enqueue, "tx_id", "began", "policy_read", "committed"),
                                 row=row), execution=execution, write_lock_wait=lock)

    def run(self):
        # Both DB routing and probes are per-cell; one cell has one clock and repository.
        self.mutate("deploy_current", revision=self.revision, matrix_cell=self.cell)
        try:
            self.floor = self.pg("""
                BEGIN READ ONLY; SET LOCAL statement_timeout = '10s';
                SELECT coalesce(max(id), 0) FROM events;
                COMMIT;
            """)
            self.target = fields(
                self.mutate("install_fixture", materializer=str(
                    self.lab.fixtures / "recipes/materialize.sh")),
                "project", "repository", "package", "dependency_project", "consumer_layer",
                "consumer_recipe_path", "consumer_unit",
            )
            require(self.target["project"].startswith("QA-Check-"), "require QA-Check-* fixture")
            self.connect_worker()
            self.mutate("allow_dispatch")
            zero = self.zero()
            held = [self.held(scope, enabled, state) for scope, enabled in TOGGLES
                    for state in ("queued", "running", "retry")]
            triggers = [self.trigger(scope, enabled, trigger) for scope, enabled in TOGGLES
                        for trigger in TRIGGERS]
            return dict(target=self.target, zero=zero, held=held, triggers=triggers)
        finally:
            self.mutate("close_cell")


def malformed(lab, cell, revision):
    """Drive one changed field and one real positive control per boundary."""
    cell_id = "--".join(cell[k] for k in PARTS)
    call = lambda op, **args: lab.call(cell_id, op, case="malformed", **args)
    seed = call("mutate", action="prepare_protocol_peer", revision=revision, matrix_cell=cell)
    try:
        overrides = sorted(seed["overrides"], key=lambda rule: (rule["layer"], rule["recipe_path"]))
        require(len(overrides) == 2 and
                (overrides[0]["layer"], overrides[0]["recipe_path"]) !=
                (overrides[1]["layer"], overrides[1]["recipe_path"]), "invalid paired-probe seed")
        policy = dict(project_enabled=True, overrides=overrides)
        good = dict(check_policy=policy)
        invalid_origin = [overrides[0] | {"recipe_path": "/absolute.bb"}, overrides[1]]
        for case, delta, response in (
            ("budget", dict(min_task_bytes=TASK_BUDGET + 1), "budget"),
            ("unordered", dict(check_policy=policy | dict(overrides=overrides[::-1])), "order"),
            ("duplicate", dict(check_policy=policy | dict(overrides=[overrides[0]] * 2)), "order"),
            ("invalid_origin", dict(check_policy=policy | dict(overrides=invalid_origin)), "identity"),
            ("missing_policy", dict(check_policy=None), "policy"),
            ("missing_project_default", dict(check_policy=dict(overrides=overrides)), "policy"),
        ):
            boundary = "scheduler" if case == "budget" else "worker"
            bad = call("probe", boundary=boundary, envelope=good | delta)
            control = call("probe", boundary=boundary, envelope=good)
            require(bad["refused"] and not control["refused"] and bad["reason"] == response,
                    f"{case} did not yield a matched acceptance and refusal")
            payload = ("check_policy", "task_bytes")
            yield dict(case=case, bad=fields(bad, *payload), control=fields(control, *payload),
                       response=bad["reason"], receipt=bad["receipt"],
                       jobs_created=bad["jobs_created"], executor_starts=bad["executor_starts"],
                       accepted_control_starts=control["executor_starts"])
    finally:
        call("mutate", action="close_cell")


def main():
    run = Path(sys.argv[1])
    lab = Lab(Path(os.environ["UBS_QA_CHECK_FIXTURES"]))
    matrix = json.loads(Path(os.environ["UBS_QA_CHECK_MATRIX"]).read_text())
    revision = matrix["ubs_revision"]
    cells = [c for c in matrix["builds"] if c["mode"] == "server"]
    with ThreadPoolExecutor(max_workers=1) as executor:
        result = {}
        for cell in cells:
            runner = Cell(lab, executor, cell, revision)
            try:
                result[runner.id] = runner.run()
            except Exception as error:
                raise RuntimeError(f"schedule {runner.id} ({runner.case})") from error
    yocto = next(c for c in cells if c["format"] == "yocto")
    report = dict(cells=result, malformed=list(malformed(lab, yocto, revision)))
    with (run / "schedule.json").open("x", encoding="utf-8") as output:
        json.dump(report, output, separators=(",", ":"), ensure_ascii=False)
        output.write("\n")


if __name__ == "__main__":
    main()
