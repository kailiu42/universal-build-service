import { expect, test } from "vitest";
import { appendChunk, restartLog } from "./logBuffer";
import { PHASE_BANNER, type LogPhase } from "./logPhase";
import { phaseRows } from "./phaseRows";

function stage(line: number, fields: Partial<LogPhase> = {}): LogPhase {
  return {
    line,
    phase: "package_build",
    source: "ubs-builder",
    format: "rpm",
    message: "Building package",
    status: "running",
    ...fields,
  };
}

function rows(mapping: ReturnType<typeof phaseRows>) {
  return Array.from({ length: mapping.count }, (_, i) => mapping.rowAt(i));
}

test("maps expanded and collapsed stages without sacrificing preamble or gaps", () => {
  const first = stage(2, { status: "ok", endLine: 6 });
  const second = stage(9, {
    status: "failed",
    endLine: 12,
  });
  const buffer = {
    ...restartLog(1),
    count: 14,
    phases: [first, second],
    hiddenLines: [1, 2, 3, 6, 8, 9, 10, 12],
  };
  const expanded = phaseRows(buffer, () => true);
  expect(rows(expanded)).toEqual([
    { kind: "line", line: 0 },
    { kind: "header", phase: first, hasContent: true },
    { kind: "line", line: 4, phase: first },
    { kind: "line", line: 5, phase: first },
    { kind: "line", line: 7 },
    { kind: "header", phase: second, hasContent: true },
    { kind: "line", line: 11, phase: second },
    { kind: "line", line: 13 },
  ]);
  expect(
    Array.from({ length: 14 }, (_, line) => expanded.indexOfLine(line)),
  ).toEqual([0, -1, -1, -1, 2, 3, -1, 4, -1, -1, -1, 6, -1, 7]);
  expect(expanded.indexOfPhase(first.line)).toBe(1);
  expect(expanded.indexOfPhase(second.line)).toBe(5);
  expect(expanded.indexOfPhase(11)).toBe(-1);
  expect(expanded.rowAt(-1)).toBeUndefined();
  expect(expanded.rowAt(expanded.count)).toBeUndefined();

  const collapsed = phaseRows(buffer, (phase) => phase === second);
  expect(rows(collapsed)).toEqual([
    { kind: "line", line: 0 },
    { kind: "header", phase: first, hasContent: true },
    { kind: "line", line: 7 },
    { kind: "header", phase: second, hasContent: true },
    { kind: "line", line: 11, phase: second },
    { kind: "line", line: 13 },
  ]);
  expect(collapsed.indexOfLine(4)).toBe(-1);
  expect(collapsed.indexOfLine(11)).toBe(4);
  expect(collapsed.keyAt(3)).toBe(expanded.keyAt(5));
  expect(collapsed.keyAt(4)).toBe(expanded.keyAt(6));
  expect(collapsed.phaseAtLine(4)).toBe(first);
  expect(collapsed.phaseAtLine(11)).toBe(second);
  expect(collapsed.phaseAtLine(7)).toBeUndefined();
  expect(collapsed.hasContent(first.line)).toBe(true);
  expect(collapsed.hasContent(7)).toBe(false);
});

test("extends a running stage as more output arrives", () => {
  const running = stage(1);
  const buffer = {
    ...restartLog(1),
    count: 4,
    phases: [running],
    hiddenLines: [1, 2],
  };
  const mapping = phaseRows(buffer, () => true);
  expect(rows(mapping)).toEqual([
    { kind: "line", line: 0 },
    { kind: "header", phase: running, hasContent: true },
    { kind: "line", line: 3, phase: running },
  ]);
  expect(mapping.phaseAtLine(4)).toBeUndefined();
  const appended = phaseRows({ ...buffer, count: 5 }, () => true);
  expect(appended.rowAt(3)).toEqual({ kind: "line", line: 4, phase: running });
});

test("caps overlapping stages but hides a late end record outside its stage", () => {
  const first = stage(0, { status: "ok", endLine: 6 });
  const second = stage(2, { status: "ok", endLine: 4 });
  const buffer = {
    ...restartLog(1),
    count: 8,
    phases: [first, second],
    hiddenLines: [0, 2, 4, 6],
  };
  const mapping = phaseRows(buffer, (phase) => phase === second);
  expect(rows(mapping)).toEqual([
    { kind: "header", phase: first, hasContent: true },
    { kind: "header", phase: second, hasContent: true },
    { kind: "line", line: 3, phase: second },
    { kind: "line", line: 5 },
    { kind: "line", line: 7 },
  ]);
  expect(mapping.indexOfLine(6)).toBe(-1);
  expect(mapping.phaseAtLine(3)).toBe(second);
  expect(mapping.phaseAtLine(5)).toBeUndefined();
});

test("does not count protocol rows as output for an empty phase", () => {
  const text = [
    "[ubs-phase] event=end phase=orphan source=builder status=ok",
    "preamble",
    PHASE_BANNER,
    "[ubs-phase] event=start phase=empty source=builder",
    PHASE_BANNER,
    "[ubs-phase] broken",
    "[ubs-phase] event=end phase=empty source=builder status=ok",
    "epilogue",
    "[ubs-ph",
  ].join("\n");
  const buffer = appendChunk(
    restartLog(1),
    { attempt: 1, offset: 0, text },
    text.length,
  );
  const phase = buffer.phases[0];
  const expanded = phaseRows(buffer, () => true);
  const collapsed = phaseRows(buffer, () => false);
  expect(rows(expanded)).toEqual([
    { kind: "line", line: 1 },
    { kind: "header", phase, hasContent: false },
    { kind: "line", line: 7 },
  ]);
  expect(rows(collapsed)).toEqual(rows(expanded));
  expect(expanded.hasContent(3)).toBe(false);
  expect(expanded.indexOfLine(8)).toBe(-1);
});
