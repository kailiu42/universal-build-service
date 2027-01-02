import type { LogBuffer } from "./logBuffer";
import type { LogPhase } from "./logPhase";

type Header = {
  kind: "header";
  key: string;
  phase: LogPhase;
  index: number;
  from: number;
  to: number;
  hasContent: boolean;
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
  | { kind: "header"; phase: LogPhase; hasContent: boolean }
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
    count: end,
    phases,
    hiddenLines,
  }: Pick<LogBuffer, "count" | "phases" | "hiddenLines">,
  expanded: (phase: LogPhase) => boolean,
) {
  const spans: Span[] = [];
  const headers: Header[] = [];
  let count = 0;
  let nextHidden = 0;

  function addLines(from: number, to: number, phase?: LogPhase) {
    if (from >= to) return;
    spans.push({ kind: "lines", index: count, from, to, phase });
    count += to - from;
  }

  function addVisibleLines(
    from: number,
    to: number,
    phase?: LogPhase,
    show = true,
  ) {
    let hasContent = false;
    while (nextHidden < hiddenLines.length && hiddenLines[nextHidden]! < to) {
      const line = hiddenLines[nextHidden++]!;
      if (line < from) continue;
      if (line > from) {
        hasContent = true;
        if (show) addLines(from, line, phase);
      }
      from = line + 1;
    }
    if (from < to) {
      hasContent = true;
      if (show) addLines(from, to, phase);
    }
    return hasContent;
  }

  let cursor = 0;
  for (let i = 0; i < phases.length; i++) {
    const phase = phases[i]!;
    const from = phase.line;
    const to = Math.min(
      end,
      phase.endLine === undefined ? end : phase.endLine + 1,
      phases[i + 1]?.line ?? end,
    );
    addVisibleLines(cursor, from);
    const header: Header = {
      kind: "header",
      key: `h:${phase.line}`,
      index: count++,
      from,
      to,
      phase,
      hasContent: false,
    };
    spans.push(header);
    headers.push(header);
    header.hasContent = addVisibleLines(from, to, phase, expanded(phase));
    cursor = to;
  }
  addVisibleLines(cursor, end);

  function spanAt(index: number) {
    if (!Number.isInteger(index) || index < 0 || index >= count) return;
    return atOrBefore(spans, index, spanIndex);
  }

  function headerAt(startLine: number) {
    const header = atOrBefore(headers, startLine, (entry) => entry.phase.line);
    if (header?.phase.line === startLine) return header;
  }

  return {
    count,
    isPhaseHeader(index: number): boolean {
      return spanAt(index)?.kind === "header";
    },
    rowAt(index: number): Row | undefined {
      const span = spanAt(index);
      if (!span) return;
      if (span.kind === "header")
        return {
          kind: "header",
          phase: span.phase,
          hasContent: span.hasContent,
        };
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
      return headerAt(startLine)?.index ?? -1;
    },
    hasContent(startLine: number): boolean {
      return headerAt(startLine)?.hasContent ?? false;
    },
    phaseAtLine(line: number): LogPhase | undefined {
      const header = atOrBefore(headers, line, (entry) => entry.from);
      if (header && line < header.to) return header.phase;
    },
  };
}
