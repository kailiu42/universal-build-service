import { CSPProvider } from "@base-ui/react/csp-provider";
import { elementScroll, useVirtualizer } from "@tanstack/react-virtual";
import {
  Check,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Download,
  ExternalLink,
  LoaderCircle,
  Pause,
  Play,
  X,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { logUrl, type LogTarget } from "../api/queries/logs";
import { getBuildStatus } from "../build/status";
import { Button } from "../components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../components/ui/select";
import { logLine, maxLogErrors, type LogBuffer } from "./logBuffer";
import { highlightLogLine } from "./logHighlight";
import type { LogPhase } from "./logPhase";
import { phaseRows } from "./phaseRows";
import type { LiveLog } from "./useLiveLog";
import "../build/build-workflow.css";

const lineHeight = 22;
const scrollEndThreshold = 2;
type ErrorSelection = { generation: LogBuffer["generation"]; line: number };
type PhaseOverrides = {
  generation: LogBuffer["generation"];
  values: ReadonlyMap<number, boolean>;
};
type LogJump = { kind: "phase" | "error"; line: number };

function PhaseHeader({
  phase,
  expanded,
  clipped,
  top,
  toggle,
}: {
  phase: LogPhase;
  expanded: boolean;
  clipped: boolean;
  top: number;
  toggle: () => void;
}) {
  const Disclosure = expanded ? ChevronDown : ChevronRight;
  const Status =
    phase.status === "ok"
      ? Check
      : phase.status === "failed"
        ? X
        : LoaderCircle;
  const message = phase.message?.slice(0, 200);
  const duration =
    phase.durationMs === undefined
      ? undefined
      : `${phase.durationMs.toLocaleString()} ms`;
  return (
    <button
      type="button"
      className="log-phase-header"
      aria-expanded={expanded}
      data-status={phase.status}
      style={{ transform: `translateY(${top}px)`, height: lineHeight }}
      onClick={toggle}
    >
      <Disclosure aria-hidden="true" />
      <strong>{phase.phase}</strong>{" "}
      <span className="log-phase-source">{phase.source}</span>{" "}
      <span className="log-phase-status">
        <Status aria-hidden="true" />
        {phase.status}
      </span>{" "}
      {duration && <span>{duration}</span>}{" "}
      {clipped && <span className="log-phase-meta">Start truncated</span>}{" "}
      {(phase.provider || phase.format) && (
        <span className="log-phase-meta">
          {[phase.provider, phase.format].filter(Boolean).join(" / ")}
        </span>
      )}{" "}
      {message && (
        <span className="log-phase-meta" title={message}>
          {message}
        </span>
      )}
    </button>
  );
}

function renderLine(line: string, highlight: boolean) {
  const output = highlight ? highlightLogLine(line) : line;
  if (typeof output === "string") return output;
  return output.map(({ text, tone, bold }, index) =>
    tone || bold ? (
      <span
        key={index}
        className={`${tone ? `log-token-${tone}` : ""}${bold ? " log-token-bold" : ""}`}
      >
        {text}
      </span>
    ) : (
      text
    ),
  );
}

function formatElapsed(seconds: number) {
  if (seconds < 60) return `${seconds}s`;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  const remainder = String(seconds % 60).padStart(2, "0");
  return hours
    ? `${hours}h ${String(minutes).padStart(2, "0")}m ${remainder}s`
    : `${minutes}m ${remainder}s`;
}

function RunningElapsed({ startedAt }: { startedAt: number }) {
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    const timer = window.setInterval(() => {
      setNow(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <span role="timer" aria-live="off" className="log-elapsed">
      Elapsed {formatElapsed(Math.max(0, now - startedAt))}
    </span>
  );
}

export function LogViewer({
  target,
  log: { buffer, job, mode, error },
  exactArchive = false,
}: {
  target: LogTarget;
  log: LiveLog;
  exactArchive?: boolean;
}) {
  const updating =
    mode === "live" || mode === "polling" || mode === "catching-up";
  const [following, setFollowing] = useState(!exactArchive);
  const [highlight, setHighlight] = useState(true);
  const [selection, setSelection] = useState<ErrorSelection | null>(null);
  const [overrides, setOverrides] = useState<PhaseOverrides | null>(null);
  const [jump, setJump] = useState<LogJump | null>(null);
  const lastJump = useRef<LogJump | null>(null);
  const viewport = useRef<HTMLDivElement>(null);
  const recoveryFrame = useRef<number | null>(null);
  const writtenScrollTop = useRef<number | null>(null);
  const {
    count,
    offset,
    firstLine,
    generation,
    errorLines,
    tailError,
    phases,
  } = buffer;
  const values = overrides?.generation === generation ? overrides.values : null;
  const isExpanded = useCallback(
    (phase: LogPhase) =>
      values?.get(phase.line) ??
      (phase.status !== "ok" || phase.phase === "package_build"),
    [values],
  );
  const mapping = useMemo(
    () => phaseRows({ count, firstLine, phases }, isExpanded),
    [count, firstLine, phases, isExpanded],
  );
  const setPhaseExpanded = (phase: LogPhase, expanded: boolean) => {
    // Only copy overrides for retained phases so repeated live updates cannot
    // keep overrides for discarded phases indefinitely.
    const next = new Map<number, boolean>();
    for (const item of phases) {
      const value =
        item.line === phase.line ? expanded : values?.get(item.line);
      if (value !== undefined) next.set(item.line, value);
    }
    setOverrides({ generation, values: next });
  };
  const setAllExpanded = (expanded: boolean) => {
    setOverrides({
      generation,
      values: new Map(phases.map(({ line }) => [line, expanded])),
    });
  };
  const errors = useMemo(
    () =>
      tailError === null
        ? errorLines
        : [
            ...errorLines.slice(errorLines.length === maxLogErrors ? 1 : 0),
            tailError,
          ],
    [errorLines, tailError],
  );
  const selected =
    selection?.generation === generation ? errors.indexOf(selection.line) : -1;
  if (selection && selected === -1) setSelection(null);
  const selectedLine = errors[selected];
  const previousError = selected === -1 ? errors.at(-1) : errors[selected - 1];
  const nextError = errors[selected + 1];
  const cancelRecovery = useCallback(() => {
    if (recoveryFrame.current === null) return;
    window.cancelAnimationFrame(recoveryFrame.current);
    recoveryFrame.current = null;
  }, []);

  function pauseFollowing() {
    cancelRecovery();
    setFollowing(false);
  }

  const rows = useVirtualizer({
    count: mapping.count,
    getScrollElement: () => viewport.current,
    estimateSize: () => lineHeight,
    getItemKey: mapping.keyAt,
    anchorTo: "end",
    followOnAppend: following,
    scrollEndThreshold,
    overscan: 8,
    scrollToFn(top, options, instance) {
      const element = instance.scrollElement;
      const before = element?.scrollTop;
      elementScroll(top, options, instance);
      const after = element?.scrollTop;
      if (after !== undefined && after !== before) {
        writtenScrollTop.current = after;
      }
    },
    onChange(instance, scrolling) {
      if (!scrolling) return;
      // Ignore only the read-back of our last write, not other scrolls
      // delivered in the same frame.
      const ownScroll =
        writtenScrollTop.current === instance.scrollElement?.scrollTop;
      writtenScrollTop.current = null;
      if (
        following &&
        !document.hidden &&
        !ownScroll &&
        instance.scrollDirection === "backward" &&
        !instance.isAtEnd()
      ) {
        pauseFollowing();
      }
    },
  });

  useLayoutEffect(() => {
    if (following && !document.hidden) rows.scrollToEnd();
  }, [rows, following, generation]);

  useLayoutEffect(() => {
    // An append can miss the virtualizer's end anchor if the viewport
    // is already behind. Check the committed geometry, not its last scroll event.
    const element = viewport.current;
    if (
      following &&
      !document.hidden &&
      element &&
      element.scrollHeight - element.clientHeight - element.scrollTop >
        scrollEndThreshold
    ) {
      rows.scrollToEnd();
    }
  }, [rows, following, mapping.count, offset]);

  useLayoutEffect(() => {
    if (!following) return;

    function recover() {
      if (document.hidden) {
        cancelRecovery();
      } else if (recoveryFrame.current === null) {
        recoveryFrame.current = window.requestAnimationFrame(() => {
          recoveryFrame.current = null;
          if (!document.hidden) rows.scrollToEnd();
        });
      }
    }

    document.addEventListener("visibilitychange", recover);
    window.addEventListener("focus", recover);
    return () => {
      document.removeEventListener("visibilitychange", recover);
      window.removeEventListener("focus", recover);
      cancelRecovery();
    };
  }, [rows, following, cancelRecovery]);

  useLayoutEffect(() => {
    if (!jump || lastJump.current === jump) return;
    lastJump.current = jump;
    const index =
      jump.kind === "phase"
        ? mapping.indexOfPhase(jump.line)
        : mapping.indexOfLine(jump.line);
    if (index !== -1) {
      rows.scrollToIndex(index, {
        align: jump.kind === "phase" ? "start" : "center",
      });
    }
  }, [rows, mapping, jump]);

  function jumpToError(line: number | undefined) {
    if (line === undefined) return;
    // Let the virtualizer commit followOnAppend=false before starting the jump.
    pauseFollowing();
    const phase = mapping.phaseAtLine(line);
    if (phase && !isExpanded(phase)) setPhaseExpanded(phase, true);
    setSelection({ generation, line });
    setJump({ kind: "error", line });
  }

  function jumpToPhase(line: number) {
    const phase = phases.find((entry) => entry.line === line);
    if (!phase) return;
    pauseFollowing();
    if (!isExpanded(phase)) setPhaseExpanded(phase, true);
    setJump({ kind: "phase", line });
  }

  const which = mode === "archived" ? "last" : "current";
  const download = `${logUrl(target)}/download?which=${which}`;
  const status =
    exactArchive && job.code == null
      ? "Archived output"
      : job.code === "building"
        ? mode === "archived"
          ? "Build finished"
          : "Building"
        : job.code
          ? `Build ${job.code}`
          : "Build status unavailable";
  const startedAt = job.started_at;
  const finishedAt = job.finished_at;
  const running =
    !exactArchive &&
    job.code === "building" &&
    (mode === "live" || mode === "polling") &&
    finishedAt == null;
  return (
    <div className="log-viewer">
      <dl className="core-toolbar log-target">
        <div>
          <dt>Repository:</dt>
          <dd>{target.repository}</dd>
        </div>
        <div>
          <dt>Architecture:</dt>
          <dd>{target.arch}</dd>
        </div>
        {job.worker && (
          <div>
            <dt>Worker:</dt>
            <dd>{job.worker}</dd>
          </div>
        )}
      </dl>
      <div
        className="log-status build-status-tone"
        data-code={job.code ?? undefined}
        data-tone={getBuildStatus(job.code ?? "").tone}
      >
        <div className="log-status-message" role="status">
          <strong>{status}</strong>
          {job.details && <span>{job.details}</span>}
          {updating && !following && <span>Following paused</span>}
          {selected !== -1 && (
            <span>
              Error {selected + 1} of {errors.length}
            </span>
          )}
          {mode === "polling" && <span>Polling every 2 seconds</span>}
          {mode === "catching-up" && <span>Reading archived output</span>}
          {error && <span className="log-stream-error">{error}</span>}
        </div>
        {startedAt != null &&
          (running ? (
            <RunningElapsed key={startedAt} startedAt={startedAt} />
          ) : (
            finishedAt != null &&
            finishedAt >= startedAt && (
              <span className="log-elapsed">
                <span aria-hidden="true">· </span>
                <span className="tw:sr-only">Elapsed </span>
                {formatElapsed(finishedAt - startedAt)}
              </span>
            )
          ))}
      </div>
      {mode !== "none" && (
        <div className="core-toolbar log-actions">
          {updating && (
            <Button
              type="button"
              variant="outline"
              onClick={() => {
                if (following) {
                  pauseFollowing();
                } else {
                  setSelection(null);
                  setFollowing(true);
                }
              }}
            >
              {following ? (
                <Pause aria-hidden="true" />
              ) : (
                <Play aria-hidden="true" />
              )}
              {following ? "Pause" : "Follow"}
            </Button>
          )}
          <label className="log-highlight-toggle">
            <input
              type="checkbox"
              checked={highlight}
              onChange={(event) => setHighlight(event.currentTarget.checked)}
            />
            Highlight log
          </label>
          <div
            className="log-error-actions"
            role="group"
            aria-label="Jump to a build error"
          >
            <Button
              type="button"
              variant="outline"
              disabled={previousError === undefined}
              focusableWhenDisabled
              onClick={() => jumpToError(previousError)}
            >
              <ChevronUp aria-hidden="true" />
              Previous error
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={nextError === undefined}
              focusableWhenDisabled
              onClick={() => jumpToError(nextError)}
            >
              <ChevronDown aria-hidden="true" />
              Next error
            </Button>
          </div>
          {!exactArchive && (
            <>
              <a
                className="body-link log-file-link"
                href={download}
                target="_blank"
                rel="noreferrer"
              >
                <ExternalLink aria-hidden="true" />
                Raw log
              </a>
              <a
                className="body-link log-file-link"
                href={download}
                download={`${target.package}-${target.repository}-${target.arch}.log`}
              >
                <Download aria-hidden="true" />
                Download full log
              </a>
            </>
          )}
        </div>
      )}
      {mode !== "none" && phases.length > 0 && (
        <div className="core-toolbar" role="group" aria-label="Build phases">
          <Button
            type="button"
            variant="outline"
            disabled={phases.every(isExpanded)}
            focusableWhenDisabled
            onClick={() => setAllExpanded(true)}
          >
            Expand all
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={!phases.some(isExpanded)}
            focusableWhenDisabled
            onClick={() => setAllExpanded(false)}
          >
            Collapse all
          </Button>
          <CSPProvider disableStyleElements>
            <Select
              modal={false}
              value={null}
              onValueChange={(value) => {
                if (value !== null) jumpToPhase(Number(value));
              }}
            >
              <SelectTrigger aria-label="Jump to phase">
                <SelectValue placeholder="Jump to phase" />
              </SelectTrigger>
              <SelectContent
                align="start"
                alignItemWithTrigger={false}
                className="tw:w-max"
              >
                {phases.map((phase, index) => (
                  <SelectItem key={phase.line} value={String(phase.line)}>
                    {`${index + 1}. ${phase.phase} (${phase.source}) — ${phase.status}`}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </CSPProvider>
        </div>
      )}
      {buffer.truncated && !exactArchive && (
        <p className="core-muted">
          Earlier output is hidden. Download the full log to see it.
        </p>
      )}
      {mode === "none" ? (
        <p className="core-muted">No build log is available for this target.</p>
      ) : (
        <div
          className="log-viewport"
          role="log"
          aria-label="Build output"
          aria-live="off"
          tabIndex={0}
          ref={viewport}
        >
          <div className="log-lines" style={{ height: rows.getTotalSize() }}>
            {rows.getVirtualItems().map((row) => {
              const item = mapping.rowAt(row.index);
              if (!item) return null;
              if (item.kind === "header") {
                const { phase } = item;
                const expanded = isExpanded(phase);
                return (
                  <PhaseHeader
                    key={row.key}
                    phase={phase}
                    expanded={expanded}
                    clipped={phase.line < firstLine}
                    top={row.start}
                    toggle={() => setPhaseExpanded(phase, !expanded)}
                  />
                );
              }
              return (
                <div
                  key={row.key}
                  className="log-line"
                  data-phase-failed={
                    item.phase?.status === "failed" || undefined
                  }
                  data-error-selected={item.line === selectedLine || undefined}
                  style={{
                    transform: `translateY(${row.start}px)`,
                    lineHeight: `${row.size}px`,
                  }}
                >
                  {renderLine(
                    logLine(buffer, item.line - firstLine),
                    highlight,
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
