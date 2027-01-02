import type { LogBuffer } from "./logBuffer";
import type { LogPhase } from "./logPhase";

type Header = {
  kind: "header";
  key: string;
  phase: LogPhase;
  index: number;
  from: number;
  to: number;
};
type Span =
  | Header
  | {
      kind: "lines";
      phase?: LogPhase;
      index: number;
      from: number;
      to: number;
    };
type Row =
  | { kind: "header"; phase: LogPhase }
  | { kind: "line"; line: number; phase?: LogPhase };

const spanIndex = (span: Span) => span.index;

function atOrBefore<T>(
  entries: readonly T[],
  key: number,
  keyOf: (entry: T) => number,
): T | undefined {
  let lo = 0;
  let hi = entries.length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (keyOf(entries[mid]!) <= key) lo = mid + 1;
    else hi = mid;
  }
  return entries[lo - 1];
}

export function phaseRows(
  {
    firstLine,
    count: lineCount,
    phases,
  }: Pick<LogBuffer, "firstLine" | "count" | "phases">,
  expanded: (phase: LogPhase) => boolean,
) {
  const end = firstLine + lineCount;
  const spans: Span[] = [];
  const headers: Header[] = [];
  const hidden: number[] = [];
  let outOfOrder = false;
  let count = 0;
  let nextHidden = 0;

  function hide(line: number) {
    if (line < firstLine || line >= end) return;
    if (line < (hidden.at(-1) ?? firstLine)) outOfOrder = true;
    hidden.push(line);
  }

  for (const phase of phases) {
    for (const line of phase.bannerLines ?? []) {
      if (line < phase.line) hide(line);
    }
    hide(phase.line);
    for (const line of phase.bannerLines ?? []) {
      if (line >= phase.line) hide(line);
    }
    if (phase.endLine !== undefined) hide(phase.endLine);
  }
  // Real stages are sequential. Overlapping records still hide their markers,
  // even when the marker falls in a different stage or in an ungrouped gap.
  if (outOfOrder) hidden.sort((a, b) => a - b);

  function addLines(from: number, to: number, phase?: LogPhase) {
    if (from >= to) return;
    spans.push({ kind: "lines", index: count, from, to, phase });
    count += to - from;
  }

  function addVisibleLines(from: number, to: number, phase?: LogPhase) {
    while (nextHidden < hidden.length && hidden[nextHidden]! < to) {
      const line = hidden[nextHidden++]!;
      if (line < from) continue;
      addLines(from, line, phase);
      from = line + 1;
    }
    addLines(from, to, phase);
  }

  let cursor = firstLine;
  for (let i = 0; i < phases.length; i++) {
    const phase = phases[i]!;
    const from = Math.max(firstLine, phase.line);
    if (from >= end) break;
    if (phase.endLine !== undefined && phase.endLine < firstLine) continue;
    // Keep the header when its start was truncated, even if a later stage
    // already superseded its body at the beginning of the retained window.
    const to = Math.max(
      from,
      Math.min(
        end,
        phase.endLine === undefined ? end : phase.endLine + 1,
        phases[i + 1]?.line ?? end,
      ),
    );
    addVisibleLines(cursor, from);
    const header: Header = {
      kind: "header",
      key: `h:${phase.line}`,
      index: count++,
      from,
      to,
      phase,
    };
    spans.push(header);
    headers.push(header);
    if (expanded(phase)) addVisibleLines(from, to, phase);
    cursor = to;
  }
  addVisibleLines(cursor, end);

  function spanAt(index: number) {
    if (!Number.isInteger(index) || index < 0 || index >= count) return;
    return atOrBefore(spans, index, spanIndex);
  }

  return {
    count,
    rowAt(index: number): Row | undefined {
      const span = spanAt(index);
      if (!span) return;
      if (span.kind === "header") return { kind: "header", phase: span.phase };
      const line = span.from + index - span.index;
      return span.phase
        ? { kind: "line", line, phase: span.phase }
        : { kind: "line", line };
    },
    keyAt(index: number): number | string {
      const span = spanAt(index);
      if (!span) return -1;
      return span.kind === "header" ? span.key : span.from + index - span.index;
    },
    indexOfLine(line: number): number {
      const span = atOrBefore(spans, line, (entry) => entry.from);
      return span?.kind === "lines" && line < span.to
        ? span.index + line - span.from
        : -1;
    },
    indexOfPhase(startLine: number): number {
      const header = atOrBefore(
        headers,
        startLine,
        (entry) => entry.phase.line,
      );
      return header?.phase.line === startLine ? header.index : -1;
    },
    phaseAtLine(line: number): LogPhase | undefined {
      const header = atOrBefore(headers, line, (entry) => entry.from);
      if (header && line < header.to) return header.phase;
    },
  };
}
