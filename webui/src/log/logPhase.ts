const phaseMarker = "[ubs-phase]";
const phasePrefix = `${phaseMarker} `;
export const PHASE_BANNER = "=".repeat(72);

type PhaseLabel = {
  phase: string;
  source: string;
  format: string;
  provider?: string;
  command?: string;
  message: string;
};

type PhaseOutcome = {
  status: "ok" | "failed";
  durationMs?: number;
  exitCode?: number;
  signal?: number;
};

type PhaseRecord =
  | ({ event: "start" } & PhaseLabel)
  | ({ event: "end" } & PhaseLabel & PhaseOutcome);

export type LogPhase = PhaseLabel &
  Partial<Omit<PhaseOutcome, "status">> & {
    line: number;
    status: "running" | PhaseOutcome["status"];
    endLine?: number;
  };

// Reserve the marker namespace even when a record is malformed. An open
// prefix may still turn into ordinary output when the next chunk arrives.
export function isPhaseMarker(line: string, complete: boolean) {
  return (
    line.startsWith(phaseMarker) ||
    (!complete &&
      line.length <= phaseMarker.length &&
      line.startsWith("[") &&
      phaseMarker.startsWith(line.replace(/\r$/, "")))
  );
}

export function parsePhaseRecord(line: string): PhaseRecord | null {
  if (!line.startsWith(phasePrefix)) return null;
  const text = line.replace(/\r?\n$|\r$/, "");
  if (/[\p{Cc}\u2028\u2029\uFFFD]/u.test(text)) return null;
  const field =
    /([a-zA-Z_][\w-]*)=("(?:[^"\\\r\n]|\\[^\r\n])*"|[^"\s]+)(?: +|$)/y;
  const values = new Map<string, string>();
  const numbers = new Map<string, number>();
  let cursor = phasePrefix.length;
  while (cursor < text.length) {
    field.lastIndex = cursor;
    const match = field.exec(text);
    if (!match) return null;
    cursor = field.lastIndex;
    const key = match[1]!;
    const raw = match[2]!;
    let value = raw;
    if (raw.startsWith('"')) {
      try {
        value = JSON.parse(raw) as string;
      } catch {
        return null;
      }
    }
    switch (key) {
      case "duration_ms":
      case "exit_code":
      case "signal": {
        if (!/^[0-9]+$/.test(value)) return null;
        const number = Number(value);
        if (!Number.isSafeInteger(number)) return null;
        numbers.set(key, number);
        break;
      }
      case "event":
      case "phase":
      case "source":
      case "format":
      case "provider":
      case "command":
      case "msg":
      case "status":
        values.set(key, value);
        break;
    }
  }
  const event = values.get("event");
  const phase = values.get("phase");
  const source = values.get("source");
  if (!phase || !source) return null;
  const label: PhaseLabel = {
    phase,
    source,
    format: values.get("format") ?? "",
    provider: values.get("provider"),
    command: values.get("command"),
    message: values.get("msg") ?? "",
  };
  if (event === "start") return { event, ...label };
  const status = values.get("status");
  if (event !== "end" || (status !== "ok" && status !== "failed")) return null;
  return {
    event,
    ...label,
    status,
    durationMs: numbers.get("duration_ms"),
    exitCode: numbers.get("exit_code"),
    signal: numbers.get("signal"),
  };
}
