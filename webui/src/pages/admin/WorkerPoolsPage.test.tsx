import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { expect, test, vi } from "vitest";
import { queryClient, sessionPath, type Schema } from "../../api/client";
import { authenticated } from "../../test/fixtures";
import { problemResponse, server } from "../../test/server";
import { WorkerPoolsPage } from "./WorkerPoolsPage";

const poolPath = "/ui-api/v1/resource-pools";
const capacity = {
  cpu_millis: 4000,
  memory_bytes: 2 ** 31,
  disk_bytes: 2 ** 32,
};
const charged = { cpu_millis: 5000, memory_bytes: 2 ** 30, disk_bytes: 0 };
const noJobs = {
  charged: { cpu_millis: 0, memory_bytes: 0, disk_bytes: 0 },
  priced_jobs: 0,
  unpriced_jobs: 0,
};
const busyPool: Schema["ResourcePool"] = {
  pool: "busy",
  online: {
    workers: 2,
    workers_without_capacity: 0,
    capacity,
    in_flight: { charged, priced_jobs: 3, unpriced_jobs: 0 },
    utilization: { cpu: 1.25, memory: 0.5, disk: 0 },
  },
  offline: {
    workers: 1,
    in_flight: { charged, priced_jobs: 2, unpriced_jobs: 1 },
  },
};
const emptyPool: Schema["ResourcePool"] = {
  pool: "empty",
  online: {
    workers: 0,
    workers_without_capacity: 0,
    capacity: null,
    in_flight: noJobs,
    utilization: null,
  },
  offline: { workers: 1, in_flight: noJobs },
};
const poolSnapshot: Schema["ResourcePools"] = {
  pools: [
    busyPool,
    emptyPool,
    {
      ...busyPool,
      pool: "partial",
      online: {
        ...busyPool.online,
        workers_without_capacity: 1,
        utilization: null,
        in_flight: { charged: null, priced_jobs: 0, unpriced_jobs: 2 },
      },
    },
  ],
};

function start(admin = true) {
  server.use(
    http.get(sessionPath, () =>
      HttpResponse.json({
        ...authenticated,
        user: { ...authenticated.user, is_admin: admin },
      }),
    ),
  );
  render(
    <QueryClientProvider client={queryClient}>
      <WorkerPoolsPage />
    </QueryClientProvider>,
  );
}

function cells(table: HTMLElement, row: string) {
  return within(
    within(table).getByRole("rowheader", { name: row }).closest("tr")!,
  )
    .getAllByRole("cell")
    .map((cell) => cell.textContent);
}

function failedSnapshot(status: 403 | 503) {
  return problemResponse({
    type: "about:blank",
    title: status === 403 ? "Forbidden" : "Unavailable",
    status,
    code: status === 403 ? "forbidden" : "unavailable",
  });
}

test("shows actual utilization and distinguishes unknown capacity", async () => {
  server.use(http.get(poolPath, () => HttpResponse.json(poolSnapshot)));
  start();
  const busy = within(await screen.findByRole("region", { name: "Pool busy" }));
  const live = busy.getByRole("table", { name: "Capacity and in-flight jobs" });
  expect(cells(live, "CPU")).toEqual(["4 cores", "5 cores", "125%", "5 cores"]);
  expect(cells(live, "Disk")).toEqual(["4 GiB", "0 B", "0%", "0 B"]);
  expect(busy.getByText("2 priced, 1 unpriced")).toBeVisible();

  const empty = within(screen.getByRole("region", { name: "Pool empty" }));
  expect(empty.getByText(/No online workers/)).toBeVisible();
  const partial = within(screen.getByRole("region", { name: "Pool partial" }));
  expect(
    partial.getByText(/Capacity is unknown for 1 online worker/),
  ).toHaveTextContent(/unpriced/);
});

test("keeps a stale pool snapshot on service failure but drops it on denial", async () => {
  let failure: 403 | 503 | undefined;
  server.use(
    http.get(poolPath, () =>
      failure ? failedSnapshot(failure) : HttpResponse.json(poolSnapshot),
    ),
  );
  const user = userEvent.setup();
  start();
  const busy = within(await screen.findByRole("region", { name: "Pool busy" }));
  const table = busy.getByRole("table", {
    name: "Capacity and in-flight jobs",
  });
  const panel = within(screen.getByRole("region", { name: "Pools" }));
  const refresh = panel.getByRole("button", { name: "Refresh pools" });
  const updated = panel.getByText(/Last updated:/).textContent;

  failure = 503;
  await user.click(refresh);
  expect(await panel.findByText(/Showing a stale snapshot/)).toBeVisible();
  expect(table).toBeVisible();
  expect(panel.getByText(/Last updated:/).textContent).toBe(updated);

  failure = 403;
  await user.click(refresh);
  expect(await panel.findByText(/Only site administrators/)).toBeVisible();
  expect(table).not.toBeInTheDocument();
  expect(panel.queryByText(/Last updated:/)).not.toBeInTheDocument();
});

test("does not ask for pool data for a signed-in non-admin", async () => {
  const getPools = vi.fn(() => HttpResponse.json(poolSnapshot));
  server.use(http.get(poolPath, getPools));
  start(false);
  expect(
    await screen.findByText("Only site administrators can access this page."),
  ).toBeVisible();
  expect(getPools).not.toHaveBeenCalled();
});

test("paginates registered pools without dropping offline capacity", async () => {
  const names = Array.from(
    { length: 51 },
    (_, index) => `pool-${String(index + 1).padStart(2, "0")}`,
  );
  server.use(
    http.get(poolPath, () =>
      HttpResponse.json({
        pools: names.map((pool) => ({ ...emptyPool, pool })),
      }),
    ),
  );
  const user = userEvent.setup();
  start();
  const pages = within(
    await screen.findByRole("navigation", { name: "Pools pagination" }),
  );
  await user.click(pages.getByRole("button", { name: "Next" }));
  const remaining = within(
    screen.getByRole("region", { name: "Pool pool-51" }),
  );
  expect(remaining.getByText(/No online workers/)).toBeVisible();
  expect(screen.queryByRole("region", { name: "Pool pool-01" })).toBeNull();
});
