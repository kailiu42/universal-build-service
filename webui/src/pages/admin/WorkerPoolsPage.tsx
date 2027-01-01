import { useQuery } from "@tanstack/react-query";
import { useId, type ReactNode } from "react";
import type { Schema } from "../../api/client";
import { resourcePoolsOptions } from "../../api/queries/resources";
import { useSession } from "../../auth";
import { Pagination } from "../../components/Pagination";
import { Button } from "../../components/ui/button";
import {
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "../../components/ui/table";
import { useClientPagination } from "../../pagination/usePagination";
import {
  formatBytes,
  formatCores,
  formatNumber,
  formatPercent,
  noData,
} from "../../resources/format";
import { AdminPage, adminProblemMessage } from "./AdminPage";

type Pool = Schema["ResourcePool"];

const resourceMetrics = [
  { name: "CPU", quantity: "cpu_millis", ratio: "cpu", format: formatCores },
  {
    name: "Memory",
    quantity: "memory_bytes",
    ratio: "memory",
    format: formatBytes,
  },
  { name: "Disk", quantity: "disk_bytes", ratio: "disk", format: formatBytes },
] as const;
const timestamp = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "short",
});
const quiet = "tw:m-0! tw:text-sm tw:text-muted-foreground";
const sectionHeading = "tw:m-0! tw:text-lg! tw:font-semibold!";
const detailHeading = "tw:m-0! tw:text-base! tw:font-semibold!";

export function WorkerPoolsPage() {
  return (
    <AdminPage title="Worker Pools">
      <AuthorizedWorkerPools />
    </AdminPage>
  );
}

function AuthorizedWorkerPools() {
  const user = useSession().data?.user;
  return user?.is_admin === true ? (
    <WorkerPools key={user.login} login={user.login} />
  ) : null;
}

function WorkerPools({ login }: { login: string }) {
  const id = useId();
  const pools = useQuery(resourcePoolsOptions(login));
  const poolSnapshot = pools.data?.snapshot;
  const { items, pagination } = useClientPagination(poolSnapshot?.pools ?? []);

  return (
    <div className="tw:grid tw:min-w-0 tw:gap-6">
      <SnapshotPanel
        title="Pools"
        busy={pools.isFetching}
        updatedAt={poolSnapshot ? pools.dataUpdatedAt : undefined}
        error={pools.error ?? pools.data?.denied}
        refresh={() => void pools.refetch()}
      >
        <p className={quiet}>Live worker capacity and in-flight charges.</p>
        {poolSnapshot?.pools.length === 0 && (
          <p className={quiet}>No registered pools.</p>
        )}
      </SnapshotPanel>

      {items.map((pool, index) => {
        const heading = `${id}-pool-${index}`;
        return (
          <section
            className="tw:grid tw:min-w-0 tw:gap-4 tw:rounded-lg tw:border tw:border-border tw:bg-card tw:p-3 tw:text-card-foreground tw:sm:p-5"
            aria-labelledby={heading}
            key={pool.pool}
          >
            <h2 id={heading} className={`${sectionHeading} tw:wrap-anywhere`}>
              Pool {pool.pool}
            </h2>
            <PoolCapacity pool={pool} />
          </section>
        );
      })}
      {items.length > 0 && <Pagination {...pagination} label="Pools" />}
    </div>
  );
}

function Timestamp({ milliseconds }: { milliseconds: number }) {
  const date = new Date(milliseconds);
  return <time dateTime={date.toISOString()}>{timestamp.format(date)}</time>;
}

function SnapshotPanel({
  title,
  busy,
  updatedAt,
  error,
  refresh,
  children,
}: {
  title: string;
  busy: boolean;
  updatedAt?: number;
  error: unknown;
  refresh: () => void;
  children: ReactNode;
}) {
  const heading = useId();
  const name = title.toLowerCase();
  return (
    <section
      aria-labelledby={heading}
      className="tw:grid tw:min-w-0 tw:content-start tw:gap-2 tw:rounded-lg tw:border tw:border-border tw:bg-card tw:p-3 tw:text-sm tw:text-card-foreground tw:sm:p-4"
    >
      <div className="tw:flex tw:flex-wrap tw:items-center tw:justify-between tw:gap-2">
        <h2 className={sectionHeading} id={heading}>
          {title}
        </h2>
        <Button
          variant="outline"
          type="button"
          onClick={refresh}
          disabled={busy}
        >
          Refresh {name}
        </Button>
      </div>
      <div role="status" className="tw:grid tw:gap-1 tw:text-muted-foreground">
        {updatedAt != null && (
          <span>
            Last updated: <Timestamp milliseconds={updatedAt} />
          </span>
        )}
        {busy && (
          <span>
            {updatedAt == null ? "Loading" : "Refreshing"} {name}…
          </span>
        )}
      </div>
      {error != null && (
        <p
          className="tw:m-0! tw:rounded-lg tw:border tw:border-destructive/30 tw:bg-destructive/5 tw:p-3 tw:text-status-failed-foreground"
          role="alert"
        >
          {updatedAt == null
            ? `Could not load ${name}.`
            : `Could not refresh ${name}. Showing a stale snapshot.`}{" "}
          {adminProblemMessage(error)}
        </p>
      )}
      {children}
    </section>
  );
}

function CapacityTable({
  caption,
  columns,
  children,
}: {
  caption: string;
  columns: readonly string[];
  children: ReactNode;
}) {
  const id = useId();
  return (
    <div
      className="tw:min-w-0 tw:overflow-x-auto tw:rounded-md tw:border tw:border-border tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-focus"
      role="region"
      aria-labelledby={id}
      tabIndex={0}
    >
      <table className="tw:w-full tw:border-collapse tw:text-sm">
        <TableCaption className="tw:sr-only" id={id}>
          {caption}
        </TableCaption>
        <TableHeader className="tw:bg-muted/50">
          <TableRow>
            {columns.map((column) => (
              <TableHead scope="col" key={column}>
                {column}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>{children}</TableBody>
      </table>
    </div>
  );
}

function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <TableRow>
      <th scope="row" className="tw:px-2 tw:py-2 tw:text-left tw:font-medium">
        {name}
      </th>
      {children}
    </TableRow>
  );
}

function JobCounts({ jobs }: { jobs: Schema["InFlight"] }) {
  return (
    <>
      {formatNumber(jobs.priced_jobs)} priced,{" "}
      {formatNumber(jobs.unpriced_jobs)} unpriced
    </>
  );
}

function PoolCapacity({ pool: { online, offline } }: { pool: Pool }) {
  const reasons: string[] = [];
  if (online.utilization == null) {
    if (online.workers === 0) reasons.push("No online workers.");
    if (online.workers_without_capacity > 0) {
      reasons.push(
        `Capacity is unknown for ${formatNumber(online.workers_without_capacity)} online ${online.workers_without_capacity === 1 ? "worker" : "workers"}.`,
      );
    }
    if (online.in_flight.unpriced_jobs > 0) {
      reasons.push("Some in-flight jobs on online workers are unpriced.");
    }
  }
  const utilization = online.utilization;
  const hasZeroCapacity =
    utilization != null &&
    resourceMetrics.some(({ ratio }) => utilization[ratio] == null);
  return (
    <div className="tw:grid tw:min-w-0 tw:gap-2">
      <h3 className={detailHeading}>Capacity and in-flight jobs</h3>
      <dl className="tw:m-0! tw:flex tw:flex-wrap tw:gap-x-5 tw:gap-y-2 tw:text-sm">
        <div>
          <dt>Online workers</dt>
          <dd>{formatNumber(online.workers)}</dd>
        </div>
        <div>
          <dt>Offline workers</dt>
          <dd>{formatNumber(offline.workers)}</dd>
        </div>
        <div>
          <dt>Jobs on online workers</dt>
          <dd>
            <JobCounts jobs={online.in_flight} />
          </dd>
        </div>
        <div>
          <dt>Jobs on offline workers</dt>
          <dd>
            <JobCounts jobs={offline.in_flight} />
          </dd>
        </div>
      </dl>
      <CapacityTable
        caption="Capacity and in-flight jobs"
        columns={[
          "Resource",
          online.workers_without_capacity > 0
            ? "Known online capacity"
            : "Online capacity",
          "Online charged",
          "Online utilization",
          "Offline charged",
        ]}
      >
        {resourceMetrics.map(({ name, quantity, ratio, format }) => (
          <Row name={name} key={name}>
            <TableCell>{format(online.capacity?.[quantity])}</TableCell>
            <TableCell>
              {format(online.in_flight.charged?.[quantity])}
            </TableCell>
            <TableCell>
              <Utilization ratio={utilization?.[ratio]} />
            </TableCell>
            <TableCell>
              {format(offline.in_flight.charged?.[quantity])}
            </TableCell>
          </Row>
        ))}
      </CapacityTable>
      {online.utilization == null && (
        <p className={quiet}>
          Utilization: {noData}. {reasons.join(" ")}
        </p>
      )}
      {hasZeroCapacity && (
        <p className={quiet}>
          Utilization is unavailable for resources with zero capacity.
        </p>
      )}
    </div>
  );
}

function Utilization({ ratio }: { ratio: number | null | undefined }) {
  if (ratio == null) return noData;
  return (
    <div className="tw:grid tw:gap-1 tw:tabular-nums">
      <span>{formatPercent(ratio)}</span>
      <div
        aria-hidden="true"
        className="tw:h-1.5 tw:w-20 tw:overflow-hidden tw:rounded-full tw:bg-muted"
      >
        <div
          className="tw:h-full tw:rounded-full tw:bg-primary"
          style={{ width: `${Math.min(1, ratio) * 100}%` }}
        />
      </div>
    </div>
  );
}

