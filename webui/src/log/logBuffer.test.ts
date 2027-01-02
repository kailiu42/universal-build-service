import { expect, test, vi } from "vitest";
import { liveLog } from "../test/fixtures/logs";
import {
  appendChunk,
  appendSnapshot,
  logLine,
  restartLog,
  type LogBuffer,
} from "./logBuffer";
import * as highlight from "./logHighlight";
import { PHASE_BANNER } from "./logPhase";

function bytes(text: string) {
  return new TextEncoder().encode(text).length;
}

function append(buffer: LogBuffer, text: string, offset = buffer.offset) {
  return appendChunk(
    buffer,
    { attempt: buffer.attempt!, offset, text },
    offset + bytes(text),
  );
}

function lines(buffer: LogBuffer) {
  return Array.from({ length: buffer.count }, (_, index) =>
    logLine(buffer, index),
  );
}

test("joins partial lines and split CRLF without dropping empty lines or counting UTF-16 units", () => {
  const start = append(restartLog(1), "hé");
  const partial = append(start, "llo\r");
  const complete = append(partial, "\n\n世\nlast");
  expect(lines(start)).toEqual(["hé"]);
  expect(lines(partial)).toEqual(["héllo"]);
  expect(lines(complete)).toEqual(["héllo", "", "世", "last"]);
  expect(complete.offset).toBe(17);
});

test("separates a gap from both partial lines, then ignores replayed bytes", () => {
  const start = append(restartLog(1), "old");
  const gap = append(start, "new", 16);
  expect(lines(gap)).toEqual(["old", "[… 13 bytes missing …]", "new"]);
  expect(lines(append(gap, "new", 16))).toEqual(lines(gap));
  expect(lines(append(gap, "new data\n", 16))).toEqual([
    "old",
    "[… 13 bytes missing …]",
    "new data",
  ]);
});

test("resumes at the server's snapshot byte offset even with lossy UTF-8 decoding", () => {
  const tail = appendSnapshot(restartLog(liveLog.attempt), {
    ...liveLog,
    text: "\uFFFD",
    end_offset: liveLog.start_offset + 1,
  });
  expect(lines(append(tail, "ok\n", liveLog.start_offset + 1))).toEqual([
    "\uFFFDok",
  ]);
  expect(tail.truncated).toBe(true);
});

test("a restart or a new polling attempt clears old output and truncation", () => {
  const previous = append(restartLog(liveLog.attempt), "error: old\nFAILED");
  const restarted = restartLog(2);
  expect(lines(restarted)).toEqual([]);
  const polled = appendSnapshot(previous, {
    ...liveLog,
    attempt: 2,
    text: "new\n",
    start_offset: 0,
    end_offset: 4,
    truncated_before: false,
  });
  expect(polled).toEqual(append(restarted, "new\n"));
  expect(polled.generation).not.toBe(previous.generation);
  expect(polled.errorLines).toEqual([]);
  expect(polled.tailError).toBeNull();
});

test("appends archive pages without losing live scrollback or marking it truncated", () => {
  const previous = append(restartLog(1), "error: live\nBad exit");
  const archived = appendSnapshot(previous, {
    ...liveLog,
    attempt: null,
    state: "archived",
    start_offset: previous.offset,
    end_offset: previous.offset + 8,
    text: " status\n",
  });
  expect(lines(archived)).toEqual(["error: live", "Bad exit status"]);
  expect(archived.truncated).toBe(false);
  expect(archived.generation).toBe(previous.generation);
  expect(archived.errorLines).toEqual([0, 1]);
});

test("replaces scrollback when an archive read rewinds to the beginning", () => {
  const previous = append(restartLog(1), "error: a longer live log\nFAILED");
  const archived = appendSnapshot(previous, {
    ...liveLog,
    attempt: null,
    state: "archived",
    start_offset: 0,
    end_offset: 8,
    text: "archive\n",
    truncated_before: false,
  });
  expect(lines(archived)).toEqual(["archive"]);
  expect(archived.offset).toBe(8);
  expect(archived.generation).not.toBe(previous.generation);
  expect(archived.errorLines).toEqual([]);
  expect(archived.tailError).toBeNull();
});

test("preserves the oldest lines and stable indices beyond 100,000 lines", () => {
  const full = append(
    restartLog(1),
    "error: first\n" + "middle\n".repeat(99_998) + "last",
  );
  const advanced = append(full, " line\n" + "next\n".repeat(301));
  expect(advanced.count).toBe(100_301);
  expect(advanced.truncated).toBe(false);
  expect(logLine(advanced, 0)).toBe("error: first");
  expect(logLine(advanced, 99_999)).toBe("last line");
  expect(logLine(advanced, 100_300)).toBe("next");
  expect(advanced.errorLines).toEqual([0]);
  expect(logLine(full, 0)).toBe("error: first");
  expect(full.truncated).toBe(false);
});

test("preserves output beyond 16 MiB of UTF-8 bytes", () => {
  const largeLine = "é".repeat(32 * 1024);
  const full = append(
    restartLog(1),
    "FAILED\n" + `${largeLine}\n`.repeat(256) + "error: ",
  );
  const next = append(full, "late failure\n");
  expect(next.truncated).toBe(false);
  expect(next.count).toBe(258);
  expect(next.errorLines).toEqual([0, 257]);
  expect(logLine(next, 0)).toBe("FAILED");
  expect(logLine(next, 256)).toBe(largeLine);
  expect(logLine(next, 257)).toBe("error: late failure");
});

test("reconciles errors across chunks, CRLF, SGR, replay and gaps", () => {
  const prefix = "[    2s] fatal \x1b[3";
  const suffix = "1mer\x1b[0mror: failed\r";
  const first = append(restartLog(1), prefix);
  expect(first.tailError).toBeNull();
  const second = append(first, suffix);
  expect(second.errorLines).toEqual([]);
  expect(second.tailError).toBe(0);

  const replay = append(second, suffix + "\nBad exit", bytes(prefix));
  expect(replay.errorLines).toEqual([0]);
  expect(replay.tailError).toBeNull();
  expect(logLine(replay, 0)).toBe(prefix + suffix.slice(0, -1));
  expect(append(replay, suffix + "\nBad exit", bytes(prefix))).toBe(replay);

  const gap = append(replay, " status\nFAILED", replay.offset + 25);
  expect(gap.errorLines).toEqual([0]);
  expect(gap.tailError).toBe(4);
  const complete = append(gap, "\r\n");
  expect(complete.errorLines).toEqual([0, 4]);
  expect(complete.tailError).toBeNull();
});

test("retains the last 500 complete errors even when a tentative error retracts", () => {
  const full = append(restartLog(1), "error: failed\n".repeat(501) + "FAILED");
  expect(full.errorLines).toEqual(Array.from({ length: 500 }, (_, i) => i + 1));
  expect(full.tailError).toBe(501);
  const retracted = append(full, "_ARG\n");
  expect(retracted.tailError).toBeNull();
  expect(retracted.errorLines).toEqual(full.errorLines);
  const next = append(retracted, "error: next\n");
  expect(next.errorLines).toEqual([...full.errorLines.slice(1), 502]);
});

test("classifies only the open tail and new lines when appending to a large log", () => {
  const full = append(restartLog(1), "build output\n".repeat(99_999) + "fa");
  const classify = vi.spyOn(highlight, "isLogError");
  try {
    const next = append(full, "tal error: late\nok\nFAILED");
    expect(next.errorLines).toEqual([99_999]);
    expect(next.tailError).toBe(100_001);
    expect(classify).toHaveBeenCalledTimes(3);
  } finally {
    classify.mockRestore();
  }
});

const phaseStart =
  '[ubs-phase] event=start phase=package_build source=bitbake format=yocto provider=podman command="bitbake -k" msg="Build the Yocto image"';
const phaseEnd =
  "[ubs-phase] event=end phase=package_build source=bitbake format=yocto provider=podman status=failed duration_ms=9 exit_code=7";

test("indexes phase records and adjacent banners identically at every byte split", () => {
  // ASCII records let each UTF-16 slice also exercise an exact wire byte split.
  const text = `${PHASE_BANNER}\r\n${phaseStart}\r\n${PHASE_BANNER}\r\noutput\r\n${phaseEnd}\r\n`;
  const complete = append(restartLog(1), text);
  expect(complete.phases).toMatchObject([
    {
      line: 1,
      endLine: 4,
      status: "failed",
      durationMs: 9,
      exitCode: 7,
    },
  ]);
  expect(complete.hiddenLines).toEqual([0, 1, 2, 4]);
  for (let split = 0; split <= text.length; split++) {
    const prefix = append(restartLog(1), text.slice(0, split));
    const next = append(prefix, text.slice(split));
    expect(next.phases, `split at byte ${split}`).toEqual(complete.phases);
    expect(next.hiddenLines, `split at byte ${split}`).toEqual(
      complete.hiddenLines,
    );
    expect(lines(next)).toEqual(lines(complete));
  }
});

test("deduplicates overlapping phase bytes without mutating earlier snapshots", () => {
  const start = append(restartLog(1), `${phaseStart}\n`);
  const end = append(start, `${phaseStart}\n${phaseEnd}\n`, 0);
  expect(end.phases).toMatchObject([{ line: 0, endLine: 1, status: "failed" }]);
  expect(start.phases).toMatchObject([{ line: 0, status: "running" }]);
  expect(append(end, "ordinary line\n").phases).toBe(end.phases);
});

test("a gap's synthetic newline cannot commit a start or end record", () => {
  const start = append(restartLog(1), phaseStart);
  const next = append(start, `${phaseStart}\n${phaseEnd}`, start.offset + 3);
  expect(next.phases).toMatchObject([{ line: 2, status: "running" }]);
  const end = append(next, `${phaseEnd}\n`, next.offset + 3);
  expect(end.phases).toMatchObject([{ line: 2, endLine: 5, status: "failed" }]);
  expect(end.hiddenLines).toEqual([0, 2, 3, 5]);
  expect(lines(end)).toEqual([
    phaseStart,
    "[… 3 bytes missing …]",
    phaseStart,
    phaseEnd,
    "[… 3 bytes missing …]",
    phaseEnd,
  ]);
});

test("pairs the most recent matching start and hides unmatched or malformed markers without discarding bytes", () => {
  const unmatched = phaseEnd.replace("source=bitbake", "source=other");
  const malformed = phaseEnd.replace("status=failed", "status=unknown");
  const text = [
    phaseStart,
    phaseStart,
    unmatched,
    malformed,
    "[ubs-phase]",
    "[ubs-phase]\tbad syntax",
    phaseEnd,
    phaseEnd,
  ];
  const buffer = append(restartLog(1), text.join("\n") + "\n");
  expect(buffer.phases).toMatchObject([
    { line: 0, endLine: 7 },
    { line: 1, endLine: 6 },
  ]);
  expect(buffer.hiddenLines).toEqual([0, 1, 2, 3, 4, 5, 6, 7]);
  expect(lines(buffer)).toEqual(text);
});

test("reconciles a tentative marker prefix when it turns into ordinary output", () => {
  const partial = append(restartLog(1), "before\n[ubs-");
  expect(partial.hiddenLines).toEqual([1]);
  const ordinary = append(partial, "worker] ready\n");
  expect(ordinary.hiddenLines).toEqual([]);
  expect(lines(ordinary)).toEqual(["before", "[ubs-worker] ready"]);
  expect(partial.hiddenLines).toEqual([1]);

  const marker = append(partial, "phase] event=start");
  expect(marker.hiddenLines).toEqual([1]);
  expect(marker.phases).toEqual([]);
});

test("retains finished and running phases beyond the old line limit", () => {
  const buffer = append(
    restartLog(1),
    `${phaseStart}\n${phaseEnd}\n${phaseStart}\n` + "output\n".repeat(100_000),
  );
  expect(buffer.phases).toMatchObject([
    { line: 0, endLine: 1, status: "failed" },
    { line: 2, status: "running" },
  ]);
  const end = append(buffer, `${phaseEnd}\n`);
  expect(end.phases).toMatchObject([
    { line: 0, endLine: 1, status: "failed" },
    { line: 2, endLine: 100_003, status: "failed" },
  ]);
});

test("retains and can close the earliest phase after more than 1,000 starts", () => {
  const otherStart = phaseStart.replace("source=bitbake", "source=other");
  const many = append(
    restartLog(1),
    `${phaseStart}\n` + `${otherStart}\n`.repeat(1001),
  );
  const end = append(many, `${phaseEnd}\n`);
  expect(end.phases.map(({ line }) => line)).toEqual(
    Array.from({ length: 1002 }, (_, i) => i),
  );
  expect(end.phases[0]).toMatchObject({ endLine: 1002, status: "failed" });
  expect(end.hiddenLines).toHaveLength(1003);
  expect(logLine(end, 0)).toBe(phaseStart);
  const restarted = appendChunk(
    end,
    { attempt: 2, offset: 0, text: "new\n" },
    4,
  );
  expect(restarted.phases).toEqual([]);
  expect(restarted.hiddenLines).toEqual([]);
  expect(lines(restarted)).toEqual(["new"]);
});
