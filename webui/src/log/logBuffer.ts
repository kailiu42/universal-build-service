import type { Schema } from "../api/client";
import { isLogError } from "./logHighlight";
import {
  isPhaseMarker,
  parsePhaseRecord,
  PHASE_BANNER,
  type LogPhase,
} from "./logPhase";

const pageSize = 256;
export const maxLogErrors = 500;
const phaseBannerLF = `${PHASE_BANNER}\n`;
const phaseBannerCRLF = `${PHASE_BANNER}\r\n`;

export type LogBuffer = {
  attempt: Schema["BuildLog"]["attempt"];
  // A restart can keep the same attempt number; an archive continuation
  // can change it without starting a new log.
  generation: object;
  offset: number;
  truncated: boolean;
  count: number;
  // Share full pages across appends rather than copying every line per event.
  // Keep line endings until display, including a possible trailing half of CRLF.
  pages: readonly (readonly string[])[];
  // Keep the tentative tail separate so it cannot permanently displace an
  // older complete error if appending to the tail changes its classification.
  errorLines: readonly number[];
  tailError: number | null;
  phases: readonly LogPhase[];
  // Sorted absolute indices, including any tentative marker at the tail.
  hiddenLines: readonly number[];
};

export function restartLog(attempt: LogBuffer["attempt"]): LogBuffer {
  return {
    attempt,
    generation: {},
    offset: 0,
    truncated: false,
    count: 0,
    pages: [],
    errorLines: [],
    tailError: null,
    phases: [],
    hiddenLines: [],
  };
}

function rawLine(pages: LogBuffer["pages"], index: number) {
  return pages[Math.floor(index / pageSize)]![index % pageSize]!;
}

export function logLine(buffer: LogBuffer, index: number) {
  return rawLine(buffer.pages, index).replace(/\r?\n$|\r$/, "");
}

export function appendChunk(
  previous: LogBuffer,
  { attempt, offset, text }: Schema["LogChunk"],
  end: number,
): LogBuffer {
  const buffer = previous.attempt === attempt ? previous : restartLog(attempt);
  return appendBytes(buffer, offset, end, text);
}

function appendBytes(
  buffer: LogBuffer,
  offset: number,
  end: number,
  text: string,
): LogBuffer {
  if (end <= buffer.offset) return buffer;

  const gap = offset - buffer.offset;
  if (gap < 0) {
    // A resumed stream can replay a chunk overlapping the current tail.
    const bytes = new TextEncoder().encode(text);
    text = new TextDecoder("utf-8", { ignoreBOM: true }).decode(
      bytes.subarray(-gap),
    );
  }
  let count = buffer.count;
  const pages = buffer.pages.slice(0, -1);
  let tail = buffer.pages.at(-1)?.slice() ?? [];
  let hiddenUpdates: number[] | undefined;
  function hide(line: number) {
    if ((hiddenUpdates ?? buffer.hiddenLines).at(-1) === line) return;
    (hiddenUpdates ??= buffer.hiddenLines.slice()).push(line);
  }
  const last = tail.at(-1);
  const openTail = last !== undefined && !last.endsWith("\n");
  if (gap > 0) {
    const marker = `[… ${gap} bytes missing …]\n`;
    text = (openTail ? "\n" : "") + marker + text;
  }
  if (openTail) {
    text = tail.pop() + text;
    count--;
    if (buffer.hiddenLines.at(-1) === count) {
      hiddenUpdates = buffer.hiddenLines.slice(0, -1);
    }
  }
  let errors: number[] | undefined;
  let errorCount = buffer.errorLines.length;
  let tailError: number | null = null;
  let phaseUpdates: LogPhase[] | undefined;
  for (let start = 0; start < text.length;) {
    const newline = text.indexOf("\n", start);
    const stop = newline === -1 ? text.length : newline + 1;
    if (tail.length === pageSize) {
      pages.push(tail);
      tail = [];
    }
    const line = text.slice(start, stop);
    const tailOpen = newline === -1;
    // A newline inserted before the gap indicator cannot complete a record.
    const syntheticEnd = start === 0 && gap > 0 && openTail;
    const marker = syntheticEnd
      ? buffer.hiddenLines.at(-1) === count
      : isPhaseMarker(line, !tailOpen);
    const record =
      marker && !tailOpen && !syntheticEnd ? parsePhaseRecord(line) : null;
    let hidden = marker;
    if (record?.event === "start") {
      const previousLine = tail.at(-1) ?? pages.at(-1)?.at(-1);
      if (previousLine === phaseBannerLF || previousLine === phaseBannerCRLF) {
        hide(count - 1);
      }
      (phaseUpdates ??= buffer.phases.slice()).push({
        phase: record.phase,
        source: record.source,
        format: record.format,
        provider: record.provider,
        command: record.command,
        message: record.message,
        line: count,
        status: "running",
      });
    } else if (record?.event === "end") {
      const phases = phaseUpdates ?? buffer.phases;
      const index = phases.findLastIndex(
        (phase) =>
          phase.status === "running" &&
          phase.phase === record.phase &&
          phase.source === record.source,
      );
      if (index !== -1) {
        (phaseUpdates ??= buffer.phases.slice())[index] = {
          ...phases[index]!,
          endLine: count,
          status: record.status,
          durationMs: record.durationMs,
          exitCode: record.exitCode,
          signal: record.signal,
        };
      }
    } else if (
      !syntheticEnd &&
      line.startsWith("=") &&
      (phaseUpdates ?? buffer.phases).at(-1)?.line === count - 1
    ) {
      hidden = tailOpen
        ? PHASE_BANNER.startsWith(line.replace(/\r$/, ""))
        : line === phaseBannerLF || line === phaseBannerCRLF;
    }
    if (hidden) hide(count);
    else if (isLogError(line)) {
      if (tailOpen) tailError = count;
      else
        (errors ??= buffer.errorLines.slice())[errorCount++ % maxLogErrors] =
          count;
    }
    tail.push(line);
    count++;
    start = stop;
  }
  if (tail.length) pages.push(tail);

  const pivot = errorCount > maxLogErrors ? errorCount % maxLogErrors : 0;
  let errorLines = errors ?? buffer.errorLines;
  if (pivot)
    errorLines = errorLines.slice(pivot).concat(errorLines.slice(0, pivot));
  return {
    attempt: buffer.attempt,
    generation: buffer.generation,
    offset: end,
    truncated: buffer.truncated,
    count,
    pages,
    errorLines,
    tailError,
    phases: phaseUpdates ?? buffer.phases,
    hiddenLines: hiddenUpdates ?? buffer.hiddenLines,
  };
}

export function appendSnapshot(
  previous: LogBuffer,
  log: Schema["BuildLog"],
  requestedOffset = previous.offset,
) {
  // The server rewinds to zero if the cursor is beyond the current log.
  // An archive has no active attempt but continues the live bytes otherwise.
  let buffer =
    log.start_offset < requestedOffset ||
    (log.state === "live" && previous.attempt !== log.attempt)
      ? restartLog(log.attempt)
      : previous;
  if (buffer.attempt !== log.attempt)
    buffer = { ...buffer, attempt: log.attempt };
  // Nonzero continuation pages are also flagged by the server. Only a
  // snapshot that begins away from zero actually skips the head here.
  if (log.truncated_before && buffer.offset === 0)
    buffer = { ...buffer, truncated: true, offset: log.start_offset };
  return appendBytes(buffer, log.start_offset, log.end_offset, log.text);
}
