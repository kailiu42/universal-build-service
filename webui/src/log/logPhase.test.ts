import { expect, test } from "vitest";
import { parsePhaseRecord } from "./logPhase";

test("parses the native builder's Rust emitter samples", () => {
  const start = String.raw`[ubs-phase] event=start phase=package_build source=rpmbuild format=rpm provider=podman command="rpmbuild -ba" msg="构建 \"RPM\"\\\u000a\u001b\u0085"`;
  expect(parsePhaseRecord(start)).toMatchObject({
    event: "start",
    phase: "package_build",
    source: "rpmbuild",
    format: "rpm",
    provider: "podman",
    command: "rpmbuild -ba",
    message: '构建 "RPM"\\\n\u001b\u0085',
  });
  const end =
    "[ubs-phase] event=end phase=package_build source=rpmbuild format=rpm provider=podman status=failed\n";
  expect(parsePhaseRecord(end)).toMatchObject({
    event: "end",
    status: "failed",
    durationMs: undefined,
    exitCode: undefined,
    signal: undefined,
  });
});

test("parses the Python Yocto emitter samples, including CRLF", () => {
  const start = String.raw`[ubs-phase] event=start phase=package_build source=bitbake format=yocto provider=podman command="bitbake -k" msg="构建 \"Yocto\"\\\u000a\u001b\u0085\u2028\u2029"`;
  const end =
    "[ubs-phase] event=end phase=package_build source=bitbake format=yocto provider=podman status=failed duration_ms=9 exit_code=7";
  expect(parsePhaseRecord(start + "\r\n")).toMatchObject({
    event: "start",
    source: "bitbake",
    command: "bitbake -k",
    message: '构建 "Yocto"\\\n\u001b\u0085\u2028\u2029',
  });
  expect(parsePhaseRecord(end + "\r\n")).toMatchObject({
    event: "end",
    status: "failed",
    durationMs: 9,
    exitCode: 7,
  });
});

test("parses the worker's Kubernetes artifact collection marker", () => {
  expect(
    parsePhaseRecord(
      "[ubs-phase] event=end phase=artifacts_collect source=ubs-worker format=yocto provider=kubernetes status=ok duration_ms=0\n",
    ),
  ).toMatchObject({
    event: "end",
    phase: "artifacts_collect",
    source: "ubs-worker",
    provider: "kubernetes",
    status: "ok",
    durationMs: 0,
  });
});

test("keeps unknown phase names and quoted key-like text without interpreting unknown fields", () => {
  expect(
    parsePhaseRecord(
      '[ubs-phase] event=start phase=future_phase source=tool msg="waiting for key=value status=failed" extra="phase=wrong"',
    ),
  ).toMatchObject({
    event: "start",
    phase: "future_phase",
    source: "tool",
    message: "waiting for key=value status=failed",
  });
  expect(
    parsePhaseRecord(
      "[ubs-phase] event=end phase=future_phase source=tool status=failed signal=9",
    ),
  ).toMatchObject({ signal: 9 });
});

test.each([
  "  [ubs-phase] event=start phase=package_build source=bitbake",
  "[ubs-phase] event=start phase=package_build",
  "[ubs-phase] event=running phase=package_build source=bitbake",
  "[ubs-phase] event=end phase=package_build source=bitbake",
  "[ubs-phase] event=end phase=package_build source=bitbake status=running",
  '[ubs-phase] event=start phase=package_build source=bitbake msg="truncated',
  String.raw`[ubs-phase] event=start phase=package_build source=bitbake msg="bad\q"`,
  '[ubs-phase] event=start phase=package_build source=bitbake msg="ok"extra=yes',
  '[ubs-phase] event=start phase=package_build source=bitbake msg="bad\uFFFD"',
  "[ubs-phase] event=end phase=package_build source=bitbake status=failed duration_ms=-1",
  "[ubs-phase] event=end phase=package_build source=bitbake status=failed duration_ms=Infinity",
  "[ubs-phase] event=end phase=package_build source=bitbake status=failed exit_code=1.5",
  "[ubs-phase] event=end phase=package_build source=bitbake status=failed signal=1e1",
])("does not interpret invalid input as a phase record: %s", (line) => {
  expect(parsePhaseRecord(line)).toBeNull();
});
