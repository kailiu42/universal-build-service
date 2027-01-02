import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useId, useRef, useState } from "react";
import { queryClient, type Schema, sessionOptions } from "../../api/client";
import { problemMessage } from "../../api/problemMessage";
import { projectOptions } from "../../api/queries/projects";
import {
  type ResourceTarget,
  buildResourcesOptions,
  useResetResourceProfile,
} from "../../api/queries/resources";
import { sourcePackageName } from "../../build/sourcePackage";
import { Pagination } from "../../components/Pagination";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "../../components/ui/alert-dialog";
import { Button } from "../../components/ui/button";
import { compareOptionLabels } from "../../lib/compareOptionLabels";
import { useClientPagination } from "../../pagination/usePagination";
import {
  formatBytes,
  formatCores,
  formatDuration,
  formatNumber,
  groupAttempts,
  isMemoryFailure,
  noData,
} from "../../resources/format";
import "../core.css";
import { ResourceLimits } from "./ResourceLimits";

type CompletedAttempt = Schema["CompletedAttempt"];
type Grant = Schema["Grant"];
type Profile = Schema["ProfileSummary"];

const finished = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "short",
});

function Datum({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="tw:min-w-0">
      <dt className="core-muted">{label}</dt>
      <dd className="tw:m-0 tw:font-medium tw:tabular-nums">{children}</dd>
    </div>
  );
}

function GrantValues({ grant }: { grant: Grant | null }) {
  if (!grant) return <p className="core-muted tw:m-0">{noData}</p>;
  return (
    <dl className="tw:m-0 tw:grid tw:grid-cols-2 tw:gap-2 tw:text-sm">
      <Datum label="-j">{formatNumber(grant.jobs)}</Datum>
      <Datum label="CPU limit">{formatCores(grant.cpu_limit_millis)}</Datum>
      <Datum label="CPU charged">{formatCores(grant.charged.cpu_millis)}</Datum>
      <Datum label="Memory charged">
        {formatBytes(grant.charged.memory_bytes)}
      </Datum>
      <Datum label="Disk charged">
        {formatBytes(grant.charged.disk_bytes)}
      </Datum>
    </dl>
  );
}

const waitReasons: Record<string, string> = {
  no_worker: "No worker is available for this architecture.",
  isolation: "No worker matches the execution provider policy.",
  worker_pool: "No worker is in the required pool.",
  capabilities: "No worker provides the required capabilities.",
  capacity: "No worker has enough capacity for this build.",
  combined: "No single worker meets all build requirements.",
};

const failureReasons: Record<string, string> = {
  memory_strong: "Memory exhausted",
  disk_strong: "Disk exhausted",
  other: "Other failure",
};

function DispatchSummary({ data }: { data: Schema["BuildResources"] }) {
  const attempt = data.current ?? data.builds[0];
  return (
    <section className="tw:grid tw:min-w-0 tw:gap-2">
      <h3 className="tw:m-0">Build resources</h3>
      <dl className="tw:m-0 tw:flex tw:flex-wrap tw:gap-4 tw:text-sm">
        <Datum label="Resource retries">
          {formatNumber(data.resource_retries)}
        </Datum>
        {data.current?.state === "scheduled" && (
          <Datum label="Wait reason">
            {data.current.wait_reason === null
              ? noData
              : (waitReasons[data.current.wait_reason] ??
                data.current.wait_reason)}
          </Datum>
        )}
      </dl>
      <div className="core-panel tw:min-w-0 tw:p-3">
        <h4 className="tw:mb-2 tw:text-sm tw:font-semibold">Actual grant</h4>
        {attempt && (
          <p className="core-muted tw:mt-0 tw:text-sm">
            {data.current?.state ?? "Latest completed"}: job {attempt.job_id}
            {data.current?.state !== "scheduled" &&
              `, attempt ${attempt.attempt}`}
          </p>
        )}
        <GrantValues grant={attempt?.grant ?? null} />
      </div>
    </section>
  );
}

function ResetProfile({
  target,
  login,
}: {
  target: ResourceTarget;
  login: string;
}) {
  const reset = useResetResourceProfile(target, login);
  const cancel = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);

  return (
    <>
      <AlertDialog
        open={open}
        onOpenChange={(next, details) => {
          if (reset.isPending) {
            details.cancel();
            return;
          }
          if (next) reset.reset();
          setOpen(next);
        }}
      >
        <AlertDialogTrigger
          render={<Button type="button" variant="destructive-outline" />}
        >
          Reset profile
        </AlertDialogTrigger>
        <AlertDialogContent initialFocus={cancel}>
          <AlertDialogHeader>
            <AlertDialogTitle>Reset resource profile?</AlertDialogTitle>
            <AlertDialogDescription>
              This clears the resource high-water marks for {target.package} on{" "}
              {target.repository} / {target.arch}. Build history is kept.
            </AlertDialogDescription>
          </AlertDialogHeader>
          {reset.error && (
            <p role="alert" className="tw:m-0 tw:text-status-failed-foreground">
              {problemMessage(reset.error)}
            </p>
          )}
          <AlertDialogFooter>
            <AlertDialogCancel
              type="button"
              ref={cancel}
              disabled={reset.isPending}
            >
              Cancel
            </AlertDialogCancel>
            <AlertDialogAction
              type="button"
              variant="destructive"
              disabled={reset.isPending}
              onClick={() =>
                reset.mutate(undefined, { onSuccess: () => setOpen(false) })
              }
            >
              {reset.isPending ? "Resetting…" : "Reset profile"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      <span role="status" className="core-muted tw:text-sm">
        {reset.isSuccess && "Resource profile reset."}
      </span>
    </>
  );
}

function HighWaterMarks({
  profile,
  target,
  adminLogin,
}: {
  profile: Profile | null;
  target: ResourceTarget;
  adminLogin: string | null;
}) {
  return (
    <section className="tw:grid tw:min-w-0 tw:gap-2">
      <header className="core-header">
        <h3>Package high-water marks</h3>
        {adminLogin && (
          <div className="core-toolbar">
            <ResetProfile target={target} login={adminLogin} />
          </div>
        )}
      </header>
      <dl className="core-panel tw:m-0 tw:flex tw:flex-wrap tw:gap-x-6 tw:gap-y-3 tw:p-3 tw:text-sm">
        <Datum label="Memory high-water mark">
          {formatBytes(profile?.memory_peak)}
        </Datum>
        <Datum label="Disk high-water mark">
          {formatBytes(profile?.disk_peak)}
        </Datum>
      </dl>
    </section>
  );
}

function AttemptDetails({
  build,
  isAdmin,
}: {
  build: CompletedAttempt;
  isAdmin: boolean;
}) {
  return (
    <details className="tw:whitespace-normal">
      <summary
        aria-label={`Details for job ${build.job_id}, attempt ${build.attempt}`}
        className="tw:min-h-6 tw:w-fit tw:cursor-pointer tw:font-medium"
      >
        Details
      </summary>
      <div className="tw:mt-2 tw:grid tw:w-60 tw:max-w-full tw:gap-3 tw:wrap-anywhere">
        <dl className="tw:m-0 tw:grid tw:grid-cols-2 tw:gap-2">
          <Datum label="Failure reason">
            {build.failure_class
              ? (failureReasons[build.failure_class] ?? build.failure_class)
              : noData}
          </Datum>
          {build.resolution_reason !== null && (
            <Datum label="Retry or stop reason">
              {build.resolution_reason}
            </Datum>
          )}
          <Datum label="CPU time">{formatDuration(build.main_cpu_ms)}</Datum>
          <Datum label="Setup duration">{formatDuration(build.setup_ms)}</Datum>
          <Datum label="Main duration">
            {formatDuration(build.main_wall_ms)}
          </Datum>
          <Datum label="Post-build duration">
            {formatDuration(build.post_ms)}
          </Datum>
          <Datum label="Peak memory including page cache">
            {formatBytes(
              build.memory_peak,
              isMemoryFailure(build.failure_class),
            )}
          </Datum>
          <Datum label="OOM kills">{formatNumber(build.oom_kills)}</Datum>
          {isAdmin && build.worker_id !== undefined && (
            <Datum label="Worker ID">{build.worker_id ?? noData}</Datum>
          )}
        </dl>
      </div>
    </details>
  );
}

function UsedAndGranted({ used, grant }: { used: string; grant?: string }) {
  return (
    <td>
      {used}
      {grant !== undefined && (
        <small className="core-muted tw:block">Granted {grant}</small>
      )}
    </td>
  );
}

function BuildHistory({
  builds,
  isAdmin,
  historyId,
}: {
  builds: CompletedAttempt[];
  isAdmin: boolean;
  historyId: string;
}) {
  const captionId = useId();
  const jobs = groupAttempts(builds);
  const rows = Array.from(jobs.values()).flatMap((attempts) =>
    Array.from(attempts.values()),
  );
  const { items, pagination } = useClientPagination(rows);
  return (
    <section className="tw:grid tw:min-w-0 tw:gap-2">
      <h3 id={historyId} className="tw:m-0">
        Build history
      </h3>
      {builds.length ? (
        <>
          <p className="core-muted tw:m-0 tw:text-sm">
            Up to 50 recent attempts with retained telemetry, grouped by job.
            CPU shows average cores during the main build. Memory shows peak
            working set; memory failures may report only a lower bound.
          </p>
          <div
            role="region"
            aria-labelledby={captionId}
            tabIndex={0}
            className="core-panel core-scroll tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-focus"
          >
            <table className="core-table tw:whitespace-nowrap">
              <caption id={captionId} className="tw:sr-only">
                Recent build attempts
              </caption>
              <thead>
                <tr>
                  <th scope="col">Job</th>
                  <th scope="col">Attempt</th>
                  <th scope="col">Finished</th>
                  <th scope="col">Outcome</th>
                  <th scope="col">-j</th>
                  <th scope="col">Main duration</th>
                  <th scope="col">CPU</th>
                  <th scope="col">Memory</th>
                  <th scope="col">Disk</th>
                  <th scope="col">Details</th>
                </tr>
              </thead>
              {Array.from(groupAttempts(items), ([job, attempts]) => (
                <tbody
                  key={job}
                  aria-label={`Job ${job}`}
                  className="tw:[&+tbody>tr:first-child>*]:border-t-2 tw:[&+tbody>tr:first-child>*]:border-border"
                >
                  {Array.from(attempts.values(), (build) => {
                    const date = new Date(build.finished_at * 1000);
                    const grant = build.grant;
                    const cpu =
                      build.main_wall_ms && build.main_cpu_ms != null
                        ? (build.main_cpu_ms * 1000) / build.main_wall_ms
                        : null;
                    return (
                      <tr key={build.attempt}>
                        <td>{job}</td>
                        <th scope="row">Attempt {build.attempt}</th>
                        <td>
                          <time dateTime={date.toISOString()}>
                            {finished.format(date)}
                          </time>
                        </td>
                        <td>{build.outcome}</td>
                        <td>{formatNumber(grant?.jobs)}</td>
                        <td>{formatDuration(build.main_wall_ms)}</td>
                        <UsedAndGranted
                          used={formatCores(cpu)}
                          grant={
                            grant
                              ? formatCores(grant.cpu_limit_millis)
                              : undefined
                          }
                        />
                        <UsedAndGranted
                          used={formatBytes(
                            build.working_set_peak,
                            isMemoryFailure(build.failure_class),
                          )}
                          grant={
                            grant
                              ? formatBytes(grant.charged.memory_bytes)
                              : undefined
                          }
                        />
                        <UsedAndGranted
                          used={formatBytes(build.disk_peak)}
                          grant={
                            grant
                              ? formatBytes(grant.charged.disk_bytes)
                              : undefined
                          }
                        />
                        <td>
                          <AttemptDetails build={build} isAdmin={isAdmin} />
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              ))}
            </table>
          </div>
          <Pagination {...pagination} label="Resource build history" />
        </>
      ) : (
        <p className="core-muted tw:m-0">
          No build attempts with telemetry yet
        </p>
      )}
    </section>
  );
}

function ReadError({
  error,
  busy,
  retry,
}: {
  error: Error;
  busy: boolean;
  retry: () => void;
}) {
  return (
    <div className="core-toolbar">
      <p role="alert" className="core-error">
        {problemMessage(error)}
      </p>
      <Button type="button" variant="outline" disabled={busy} onClick={retry}>
        Retry
      </Button>
    </div>
  );
}

function TargetResources({
  target,
  login,
  isAdmin,
}: {
  target: ResourceTarget;
  login: string | null;
  isAdmin: boolean;
}) {
  const resources = useQuery(buildResourcesOptions(target, login));
  const historyId = useId();
  if (resources.isError) {
    return (
      <ReadError
        error={resources.error}
        busy={resources.isFetching}
        retry={() => void resources.refetch()}
      />
    );
  }
  if (resources.isPending) {
    return <p className="core-muted tw:m-0">Loading build resources…</p>;
  }
  const data = resources.data;
  return (
    <>
      <DispatchSummary data={data} />
      <HighWaterMarks
        profile={data.profile}
        target={target}
        adminLogin={isAdmin ? login : null}
      />
      <BuildHistory
        builds={data.builds}
        isAdmin={isAdmin}
        historyId={historyId}
      />
    </>
  );
}

export function ResourcesPage({
  project,
  pkg,
  repository,
  arch,
  onTargetChange,
}: {
  project: string;
  pkg: string;
  repository?: string;
  arch?: string;
  onTargetChange: (repository: string, arch: string) => void;
}) {
  const session = useQuery(
    { ...sessionOptions, refetchOnMount: "always" },
    queryClient,
  );
  const projectQuery = useQuery(projectOptions(project));
  const selectId = useId();
  const targets = projectQuery.data?.repositories.flatMap((repo) =>
    repo.archs.map((architecture) => ({
      repository: repo.name,
      arch: architecture,
      label: `${repo.name} / ${architecture}`,
      value: JSON.stringify([repo.name, architecture]),
    })),
  );
  // Preserve the configured default target independently of display order.
  const selected = targets?.find(
    (target) =>
      (repository === undefined || target.repository === repository) &&
      (arch === undefined || target.arch === arch),
  );
  targets?.sort((a, b) => compareOptionLabels(a.label, b.label));
  const user = session.data?.user;
  const login = user?.login ?? null;

  return (
    <div className="core-page">
      <header className="core-header">
        <h2>Resources</h2>
        {targets?.length && !projectQuery.isError ? (
          <div className="tw:grid tw:min-w-0 tw:max-w-full tw:gap-1">
            <label htmlFor={selectId} className="tw:text-sm tw:font-medium">
              Build target
            </label>
            <select
              id={selectId}
              className="tw:min-h-(--target-size) tw:min-w-0 tw:max-w-full tw:rounded-md tw:border tw:border-input tw:bg-background tw:px-2 tw:text-foreground"
              value={selected?.value ?? ""}
              onChange={(event) => {
                const target = targets.find(
                  ({ value }) => value === event.currentTarget.value,
                );
                if (target) onTargetChange(target.repository, target.arch);
              }}
            >
              {!selected && (
                <option value="" disabled>
                  Select a build target
                </option>
              )}
              {targets.map(({ value, label }) => (
                <option key={value} value={value}>
                  {label}
                </option>
              ))}
            </select>
          </div>
        ) : null}
      </header>
      {projectQuery.isError ? (
        <ReadError
          error={projectQuery.error}
          busy={projectQuery.isFetching}
          retry={() => void projectQuery.refetch()}
        />
      ) : projectQuery.isPending ? (
        <p className="core-muted tw:m-0">Loading build targets…</p>
      ) : !targets?.length ? (
        <p className="core-muted tw:m-0">No build targets are configured.</p>
      ) : !selected ? (
        <p className="core-muted tw:m-0">
          The requested build target is unavailable. Select a different target.
        </p>
      ) : session.isError ? (
        <ReadError
          error={session.error}
          busy={session.isFetching}
          retry={() => void session.refetch()}
        />
      ) : !session.isFetchedAfterMount ? (
        <p className="core-muted tw:m-0">Checking session…</p>
      ) : (
        <TargetResources
          key={JSON.stringify([project, pkg, selected.value, login])}
          target={{
            project,
            package: pkg,
            repository: selected.repository,
            arch: selected.arch,
          }}
          login={login}
          isAdmin={user?.is_admin === true}
        />
      )}
      <ResourceLimits project={project} pkg={sourcePackageName(pkg)} />
    </div>
  );
}
