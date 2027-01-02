import { expect, test } from "vitest";
import { restartLog } from "./logBuffer";
import type { LogPhase } from "./logPhase";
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
  const first = stage(2, { status: "ok", endLine: 6, bannerLines: [1, 3] });
  const second = stage(9, {
    status: "failed",
    endLine: 12,
    bannerLines: [8, 10],
  });
  const buffer = { ...restartLog(1), count: 14, phases: [first, second] };
  const expanded = phaseRows(buffer, () => true);
  expect(rows(expanded)).toEqual([
    { kind: "line", line: 0 },
    { kind: "header", phase: first },
    { kind: "line", line: 4, phase: first },
    { kind: "line", line: 5, phase: first },
    { kind: "line", line: 7 },
    { kind: "header", phase: second },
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
    { kind: "header", phase: first },
    { kind: "line", line: 7 },
    { kind: "header", phase: second },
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
});

test("anchors a truncated header at the first retained row and extends a running stage to the tail", () => {
  const first = stage(3, { status: "ok", endLine: 22, bannerLines: [2, 4] });
  const running = stage(24, { bannerLines: [25] });
  const buffer = {
    ...restartLog(1),
    truncated: true,
    firstLine: 20,
    count: 8,
    phases: [first, running],
  };
  const mapping = phaseRows(buffer, () => true);
  expect(rows(mapping)).toEqual([
    { kind: "header", phase: first },
    { kind: "line", line: 20, phase: first },
    { kind: "line", line: 21, phase: first },
    { kind: "line", line: 23 },
    { kind: "header", phase: running },
    { kind: "line", line: 26, phase: running },
    { kind: "line", line: 27, phase: running },
  ]);
  expect(mapping.indexOfPhase(3)).toBe(0);
  expect(mapping.keyAt(0)).toBe("h:3");
  expect(mapping.keyAt(1)).toBe(20);
  expect(mapping.indexOfLine(19)).toBe(-1);
  expect(mapping.indexOfLine(20)).toBe(1);
  expect(mapping.indexOfLine(27)).toBe(6);
  expect(mapping.phaseAtLine(27)).toBe(running);
  expect(mapping.phaseAtLine(28)).toBeUndefined();
  const appended = phaseRows({ ...buffer, count: 9 }, () => true);
  expect(appended.rowAt(7)).toEqual({ kind: "line", line: 28, phase: running });
});

test("caps overlapping stages but hides a late end record outside its stage", () => {
  const first = stage(0, { status: "ok", endLine: 6 });
  const second = stage(2, { status: "ok", endLine: 4 });
  const buffer = { ...restartLog(1), count: 8, phases: [first, second] };
  const mapping = phaseRows(buffer, (phase) => phase === second);
  expect(rows(mapping)).toEqual([
    { kind: "header", phase: first },
    { kind: "header", phase: second },
    { kind: "line", line: 3, phase: second },
    { kind: "line", line: 5 },
    { kind: "line", line: 7 },
  ]);
  expect(mapping.indexOfLine(6)).toBe(-1);
  expect(mapping.phaseAtLine(3)).toBe(second);
  expect(mapping.phaseAtLine(5)).toBeUndefined();
});
