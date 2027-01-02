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
  useId,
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
const phaseHeight = 44;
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
  top,
  toggle,
}: {
  phase: LogPhase;
  expanded: boolean;
  top: number;
  toggle?: () => void;
}) {
  const Disclosure = expanded ? ChevronDown : ChevronRight;
  const Status =
    phase.status === "ok"
      ? Check
      : phase.status === "failed"
        ? X
        : LoaderCircle;
  const detail = [phase.provider, phase.format, phase.message?.slice(0, 200)]
    .filter(Boolean)
    .join(" · ");
  const duration =
    phase.durationMs === undefined
      ? undefined
      : `${phase.durationMs.toLocaleString()} ms`;
  const props = {
    className: "log-phase-header",
    "data-status": phase.status,
    style: { transform: `translateY(${top}px)`, height: phaseHeight },
  };
  const content = (
    <>
      <span className="log-phase-disclosure">
        {toggle && <Disclosure aria-hidden="true" />}
      </span>
      <span className="log-phase-icon">
        <Status aria-hidden="true" />
      </span>
      <span className="log-phase-label">
        <strong title={phase.phase}>{phase.phase}</strong>{" "}
        <span className="log-phase-source" title={phase.source}>
          {phase.source}
        </span>{" "}
        {detail && (
          <span className="log-phase-meta" title={detail}>
            {detail}
          </span>
        )}
      </span>
      <span className="log-phase-duration">{duration}</span>
      <span className="log-phase-status">
        {phase.status === "ok"
          ? "Passed"
          : phase.status === "failed"
            ? "Failed"
            : "Running"}
      </span>
    </>
  );
  return toggle ? (
    <button {...props} type="button" aria-expanded={expanded} onClick={toggle}>
      {content}
    </button>
  ) : (
    <div {...props}>{content}</div>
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
  const hasLog = mode !== "none";
  const [following, setFollowing] = useState(!exactArchive);
  const [highlight, setHighlight] = useState(true);
  const [wrap, setWrap] = useState(false);
  const optionsId = useId();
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
    generation,
    errorLines,
    tailError,
    phases,
    hiddenLines,
  } = buffer;
  const values = overrides?.generation === generation ? overrides.values : null;
  const isExpanded = useCallback(
    (phase: LogPhase) =>
      values?.get(phase.line) ??
      (phase.status !== "ok" || phase.phase === "package_build"),
    [values],
  );
  const mapping = useMemo(
    () => phaseRows({ count, phases, hiddenLines }, isExpanded),
    [count, phases, hiddenLines, isExpanded],
  );
  const expandable = phases.filter(({ line }) => mapping.hasContent(line));
  const setPhaseExpanded = (phase: LogPhase, expanded: boolean) => {
    const next = new Map(values);
    next.set(phase.line, expanded);
    setOverrides({ generation, values: next });
  };
  const setAllExpanded = (expanded: boolean) => {
    setOverrides({
      generation,
      values: new Map(expandable.map(({ line }) => [line, expanded])),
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
    estimateSize: (index) =>
      mapping.isPhaseHeader(index) ? phaseHeight : lineHeight,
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
    const element = viewport.current;
    if (!hasLog || !element) return;
    // Cached heights for offscreen rows depend on both wrapping and width.
    const remeasure = () => {
      rows.measure();
      if (wrap) {
        for (const line of element.querySelectorAll<HTMLDivElement>(
          ".log-line",
        )) {
          rows.measureElement(line);
        }
      }
      if (rows.options.followOnAppend && !document.hidden) rows.scrollToEnd();
    };

    remeasure();
    if (!wrap) return;
    let width = element.clientWidth;
    const observer = new ResizeObserver(() => {
      if (width === element.clientWidth) return;
      width = element.clientWidth;
      remeasure();
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [rows, wrap, hasLog]);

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
    if (mapping.hasContent(line) && !isExpanded(phase))
      setPhaseExpanded(phase, true);
    setJump({ kind: "phase", line });
  }

  const which = mode === "archived" ? "last" : "current";
  const download = `${logUrl(target)}/download?which=${which}`;
  const status = exactArchive
    ? "Archived output"
    : job.code === "building"
      ? mode === "archived"
        ? "Build finished"
        : "Building"
      : job.code
        ? `Build ${job.code}`
        : "Build status unavailable";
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
          <label
            className="log-display-toggle"
            htmlFor={`${optionsId}-highlight`}
          >
            <input
              id={`${optionsId}-highlight`}
              type="checkbox"
              checked={highlight}
              onChange={(event) => setHighlight(event.currentTarget.checked)}
            />
            Highlight log
          </label>
          <label className="log-display-toggle" htmlFor={`${optionsId}-wrap`}>
            <input
              id={`${optionsId}-wrap`}
              type="checkbox"
              checked={wrap}
              onChange={(event) => setWrap(event.currentTarget.checked)}
            />
            Wrap lines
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
            disabled={expandable.every(isExpanded)}
            focusableWhenDisabled
            onClick={() => setAllExpanded(true)}
          >
            Expand all
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={!expandable.some(isExpanded)}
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
          The server returned a partial log. Download the raw log to check for
          earlier output.
        </p>
      )}
      <div
        className="log-status build-status-tone"
        role="status"
        data-code={job.code ?? undefined}
        data-tone={getBuildStatus(job.code ?? "").tone}
      >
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
      {mode === "none" ? (
        <p className="core-muted">No build log is available for this target.</p>
      ) : (
        <div
          className="log-viewport"
          data-wrap={wrap || undefined}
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
                const { phase, hasContent } = item;
                const expanded = isExpanded(phase);
                return (
                  <PhaseHeader
                    key={row.key}
                    phase={phase}
                    expanded={expanded}
                    top={row.start}
                    toggle={
                      hasContent
                        ? () => setPhaseExpanded(phase, !expanded)
                        : undefined
                    }
                  />
                );
              }
              return (
                <div
                  key={row.key}
                  className="log-line"
                  ref={wrap ? rows.measureElement : undefined}
                  data-index={row.index}
                  data-phase-body={!!item.phase || undefined}
                  data-phase-failed={
                    item.phase?.status === "failed" || undefined
                  }
                  data-error-selected={item.line === selectedLine || undefined}
                  style={{
                    transform: `translateY(${row.start}px)`,
                  }}
                >
                  {renderLine(logLine(buffer, item.line), highlight)}
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
