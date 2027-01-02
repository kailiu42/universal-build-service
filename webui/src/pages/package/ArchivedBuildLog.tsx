import { useQuery, useSuspenseQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { sessionOptions, type Schema } from "../../api/client";
import { ProblemError } from "../../api/problem";
import { attemptLogOptions, type LogTarget } from "../../api/queries/logs";
import { Button } from "../../components/ui/button";
import {
  appendSnapshot,
  restartLog,
  type LogBuffer,
} from "../../log/logBuffer";
import { LogViewer } from "../../log/LogViewer";

export function ArchivedBuildLog({
  target,
  jobId,
  attempt,
}: {
  target: LogTarget;
  jobId: number;
  attempt: number;
}) {
  const { data: session } = useSuspenseQuery(sessionOptions);
  const login = session.user?.login;
  return (
    <section className="core-page core-live-log">
      <header className="core-header">
        <h2>Archived Build Log</h2>
        <Link
          className="body-link"
          to="/package/live_build_log/$project/$package/$repository/$arch"
          params={target}
          search={{}}
        >
          Open current build log
        </Link>
      </header>
      <p className="core-muted">
        Job {jobId}, attempt {attempt} ({target.package}, {target.repository} /{" "}
        {target.arch})
      </p>
      <ArchiveOutput
        key={login ?? ""}
        target={target}
        jobId={jobId}
        attempt={attempt}
        login={login}
      />
    </section>
  );
}

function archiveError(error: Error) {
  if (error instanceof ProblemError) {
    switch (error.status) {
      case 401:
        return "Sign in to view this archived log.";
      case 403:
        return "You don’t have permission to view this archived log.";
      case 404:
        return "This attempt or its archived log wasn’t found. The log may have expired.";
      case 410:
        return "This archived log has expired.";
    }
  }
  return "Couldn’t load the archived log.";
}

function ArchiveOutput({
  target,
  jobId,
  attempt,
  login,
}: {
  target: LogTarget;
  jobId: number;
  attempt: number;
  login: string | undefined;
}) {
  const [archive, setArchive] = useState<{
    buffer: LogBuffer;
    job?: Schema["LogStatus"];
    complete: boolean;
  }>(() => ({ buffer: restartLog(attempt), complete: false }));
  const { buffer, job, complete } = archive;
  const page = useQuery({
    ...attemptLogOptions(target, jobId, attempt, buffer.offset, login),
    enabled: !complete,
  });
  // Do not advance using cached data while a fresh request is pending.
  if (!complete && page.isSuccess && !page.isFetching) {
    const output = page.data;
    setArchive(
      output.end_offset === buffer.offset
        ? { ...archive, complete: true }
        : { buffer: appendSnapshot(buffer, output), job: output.job, complete },
    );
  }

  return (
    <>
      {job && (
        <LogViewer
          target={target}
          log={{ buffer, job, mode: "archived" }}
          exactArchive
        />
      )}
      {complete ? (
        !job && <p role="status">This archived log is empty.</p>
      ) : page.isError && !page.isFetching ? (
        <div className="core-toolbar">
          <p role="alert">{archiveError(page.error)}</p>
          <Button
            type="button"
            variant="outline"
            onClick={() => void page.refetch()}
          >
            Retry
          </Button>
        </div>
      ) : (
        <p className="core-muted" role="status">
          {job ? "Loading more archived output…" : "Loading archived log…"}
        </p>
      )}
    </>
  );
}
