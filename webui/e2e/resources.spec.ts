import type { Locator, Page } from "@playwright/test";
import { anonymous, authenticated } from "../src/test/fixtures";
import { admin } from "./support/adminFixtures";
import { checkA11y, expect, test } from "./support/mockApi";
import {
  buildResourcesPath,
  coldResources,
  kvmFailureResources,
  mockPackageResources,
  mockWorkerPools,
  optionsPath,
  packageResourcesUrl,
  policyPath,
  poolsPath,
  queuedResources,
  resourcePolicy,
  workerPoolsUrl,
  retryReason,
} from "./support/resourceFixtures";

const editLimits = { name: "Edit resource limits", exact: true } as const;
const saveLimits = { name: "Save resource limits", exact: true } as const;
const maxJobs = "Maximum jobs (-j)";
const noData = "No data";

function history(page: Page) {
  return page.getByRole("table", { name: "Recent build attempts" });
}

function attempt(group: Locator, number: number) {
  return group.getByRole("row").filter({
    has: group.page().getByRole("rowheader", {
      name: `Attempt ${number}`,
      exact: true,
    }),
  });
}

async function tabTo(page: Page, control: Locator) {
  for (let i = 0; i < 40; i++) {
    if (await control.evaluate((element) => element === document.activeElement))
      return;
    await page.keyboard.press("Tab");
  }
  await expect(control).toBeFocused();
}

test("opens project resource policy and saves an execution provider and worker pool by keyboard", async ({
  page,
}) => {
  await page.route("/ui-api/v1/session", (route) =>
    route.fulfill({ json: admin }),
  );
  await page.route(optionsPath, (route) =>
    route.fulfill({
      json: { capabilities: [], worker_pools: ["standby", "archive"] },
    }),
  );
  let document = { ...resourcePolicy("admin"), project_policy: null };
  let etag = '"project-policy-1"';
  await page.route("/ui-api/v1/projects/Factory/resource-policy", (route) => {
    const request = route.request();
    if (request.method() === "PUT") {
      expect(request.headers()["if-match"]).toBe(etag);
      const policy = request.postDataJSON() as NonNullable<
        typeof document.policy
      >;
      document = {
        ...document,
        policy,
        effective: {
          ...document.effective,
          execution_provider: policy.execution_provider ?? "auto",
          worker_pool: policy.worker_pool ?? null,
        },
      };
      etag = '"project-policy-2"';
    }
    return route.fulfill({ json: document, headers: { ETag: etag } });
  });
  await page.goto("/project/show/Factory");
  await page
    .getByRole("navigation", { name: "Project", exact: true })
    .getByRole("link", { name: "Resource Policy", exact: true })
    .click();
  await expect(page).toHaveURL("/project/resources/Factory");
  const edit = page.getByRole("button", { name: "Edit resource policy" });
  await tabTo(page, edit);
  await page.keyboard.press("Enter");
  const provider = page.getByLabel("Execution provider", { exact: true });
  await expect(provider.locator("option")).toHaveText([
    "Inherit",
    "Automatic (scheduler selects)",
    "Kubernetes (Kata VM)",
    "Kubernetes (user namespaces)",
    "KVM (virtual machine)",
    "Podman (container)",
  ]);
  await tabTo(page, provider);
  await page.keyboard.press("Home");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await expect(provider).toHaveValue("k8s-kata");
  const pool = page.getByLabel("Worker pool", { exact: true });
  await expect(pool).toBeEnabled();
  await expect(pool.locator("option")).toHaveText([
    "Inherit",
    "archive",
    "builders",
    "standby",
  ]);
  await tabTo(page, pool);
  await page.keyboard.press("End");
  await expect(pool).toHaveValue("standby");
  await checkA11y(page);
  await tabTo(page, page.getByRole("button", { name: "Save resource policy" }));
  await page.keyboard.press("Enter");
  await expect(edit).toBeVisible();
  await page.reload();
  await expect(
    page.getByText("Kubernetes (Kata VM)", { exact: true }),
  ).toHaveCount(2);
  await expect(page.getByText("standby", { exact: true })).toHaveCount(2);
});

test("shows the applied grant separately from the package high-water marks", async ({
  page,
}) => {
  await mockPackageResources(page);
  await page.goto(packageResourcesUrl);

  await expect(
    page.getByRole("heading", { name: "Actual grant", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("Memory charged", { exact: true }).locator("+ dd"),
  ).toHaveText("12 GiB");
  await expect(
    page.getByText("Memory high-water mark", { exact: true }).locator("+ dd"),
  ).toHaveText("10 GiB");
});

test("shows the dispatcher wait reason while a job has no actual grant", async ({
  page,
}) => {
  await mockPackageResources(page, { resources: queuedResources });
  await page.goto(packageResourcesUrl);
  await expect(
    page.getByText("Wait reason", { exact: true }).locator("+ dd"),
  ).toHaveText("No worker has enough capacity for this build.");
  await expect(
    page.getByText("Resource retries", { exact: true }).locator("+ dd"),
  ).toHaveText("0");
});

test("shows empty states instead of zero telemetry on a cold target", async ({
  page,
}) => {
  await mockPackageResources(page, { resources: coldResources });
  await page.goto(packageResourcesUrl);

  for (const label of [
    "Memory high-water mark",
    "Disk high-water mark",
    "Resource retries",
  ]) {
    await expect(
      page.getByText(label, { exact: true }).locator("+ dd"),
    ).toHaveText(noData);
  }
  await expect(page.getByText(/no build attempts/i)).toBeVisible();
  await expect(history(page).getByRole("rowheader")).toHaveCount(0);
  await expect(page.getByText("Granted", { exact: true })).toHaveCount(0);
  await expect(
    page
      .getByRole("main")
      .getByText(/^0(?:[.,]0+)?(?:\s*(?:%|GiB|MiB|cores?|s|ms))?$/),
  ).toHaveCount(0);
});

test("keeps KVM failure grants when memory and disk observations are missing", async ({
  page,
}) => {
  await mockPackageResources(page, { resources: kvmFailureResources });
  await page.goto(packageResourcesUrl);

  const row = attempt(history(page), 1);
  await expect(row).toBeVisible();
  for (const grant of [8, 16])
    await expect(
      row.getByRole("cell").filter({
        hasText: new RegExp(
          `${noData}\\s*Granted\\s+${grant}(?:\\.0+)?\\s+GiB`,
        ),
      }),
    ).toBeVisible();
});

test("shows resource retries and the reason for the increased grant across attempts", async ({
  page,
}) => {
  await mockPackageResources(page);
  await page.goto(packageResourcesUrl);

  const job = history(page).getByRole("rowgroup", {
    name: "Job 710",
    exact: true,
  });
  const failed = attempt(job, 1);
  const retry = attempt(job, 2);
  await expect(failed).toContainText(/at least 8(?:\.0+)?\s*GiB/i);
  await expect(
    page.getByText("Resource retries", { exact: true }).locator("+ dd"),
  ).toHaveText("1");
  await expect(retry).toContainText(/Granted\s+12(?:\.0+)?\s*GiB/);
  await job
    .getByLabel("Details for job 710, attempt 1", { exact: true })
    .click();
  await expect(
    job.getByText("Memory exhausted", { exact: true }),
  ).toBeVisible();
  await expect(job.getByText(retryReason, { exact: true })).toBeVisible();
});

for (const [viewer, session] of [
  ["anonymous visitor", anonymous],
  ["signed-in reader", authenticated],
] as const) {
  test(`${viewer} can see the limits but cannot edit them or reset the profile`, async ({
    page,
  }) => {
    const optionsRequests: string[] = [];
    page.on("request", (request) => {
      if (new URL(request.url()).pathname === optionsPath)
        optionsRequests.push(request.method());
    });
    await page.route("/ui-api/v1/session", (route) =>
      route.fulfill({ json: session }),
    );
    await mockPackageResources(page);
    await page.goto(packageResourcesUrl);

    await expect(
      page.getByRole("heading", { name: "Resource limits", exact: true }),
    ).toBeVisible();
    await expect(
      page.getByRole("status").filter({ hasText: /read.only/i }),
    ).toBeVisible();
    const jobsPolicy = page.getByRole("heading", {
      name: maxJobs,
      exact: true,
    });
    await expect(
      jobsPolicy
        .locator("..")
        .getByText("Effective", { exact: true })
        .locator("+ dd"),
    ).toHaveText("8");
    await expect(page.getByRole("button", editLimits)).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: /reset profile/i }),
    ).toHaveCount(0);
    expect(optionsRequests).toEqual([]);
  });
}

test("a maintainer saves maximum jobs by keyboard at 320px without rewriting admin limits", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 740 });
  const policy = resourcePolicy("maintainer");
  const state = await mockPackageResources(page, { policy });
  await page.goto(packageResourcesUrl);

  const edit = page.getByRole("button", editLimits);
  await expect(edit).toBeVisible();
  await tabTo(page, edit);
  await page.keyboard.press("Enter");
  const fields = page.getByRole("group", editLimits);
  await expect(fields).toBeFocused();

  const provider = fields.getByLabel("Execution provider", { exact: true });
  const jobs = fields.getByLabel(maxJobs, { exact: true });
  for (const field of [
    "Worker pool",
    "CPU cap (cores)",
    "Memory cap (GiB)",
    "Disk cap (GiB)",
  ])
    await expect(fields.getByLabel(field, { exact: true })).toBeDisabled();
  await expect(
    fields.getByText(/only site administrators can change this/i).first(),
  ).toBeVisible();
  await expect(provider).toHaveValue("kvm");
  for (const value of ["", "auto", "podman", "k8s-userns", "k8s-kata"])
    await expect(provider.locator(`option[value="${value}"]`)).toBeDisabled();
  await expect(
    fields.getByText(
      /switching from a specific execution provider.*requires a site administrator/i,
    ),
  ).toBeVisible();

  await page.keyboard.press("Tab");
  await expect(provider).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(jobs).toBeFocused();
  await expect(jobs).toHaveValue("8");
  await page.keyboard.press("ControlOrMeta+a");
  await page.keyboard.type("6");
  await expect(jobs).toHaveValue("6");
  const save = page.getByRole("button", saveLimits);
  await tabTo(page, save);
  await page.keyboard.press("Enter");

  await expect(
    page.getByRole("status").filter({ hasText: /resource limits saved/i }),
  ).toBeVisible();
  await expect(edit).toBeFocused();
  expect(state.writes).toEqual([
    {
      ifMatch: '"policy-1"',
      csrf: authenticated.csrf_token,
      body: { ...policy.policy, max_jobs: 6 },
    },
  ]);
});

test("a conflicting resource policy retains the draft until the user reloads", async ({
  page,
}) => {
  const policy = resourcePolicy("maintainer");
  const state = await mockPackageResources(page, { policy });
  await page.goto(packageResourcesUrl);
  const edit = page.getByRole("button", editLimits);
  await edit.click();
  const jobs = page.getByLabel(maxJobs, { exact: true });
  await jobs.fill("6");
  state.replacePolicy({
    ...policy,
    policy: { ...policy.policy, max_jobs: 10 },
    effective: { ...policy.effective, max_jobs: 10 },
  });

  const save = page.getByRole("button", saveLimits);
  await save.click();
  const conflict = page.getByRole("alert").filter({ hasText: /conflict/i });
  await expect(conflict).toBeFocused();
  await expect(jobs).toHaveValue("6");
  await expect(save).toBeDisabled();
  await conflict
    .getByRole("button", { name: /reload latest resource limits/i })
    .click();
  await expect(edit).toBeFocused();
  await edit.click();
  await expect(jobs).toHaveValue("10");
  expect(state.writes).toHaveLength(1);
  expect(state.writes[0]?.ifMatch).toBe('"policy-1"');
});

test("resetting the profile requires confirmation and preserves build history", async ({
  page,
}) => {
  await page.route("/ui-api/v1/session", (route) =>
    route.fulfill({ json: admin }),
  );
  const state = await mockPackageResources(page, {
    policy: resourcePolicy("admin"),
  });
  await page.goto(packageResourcesUrl);

  const reset = { name: "Reset profile", exact: true } as const;
  const trigger = page.getByRole("button", reset);
  const dialog = page.getByRole("alertdialog", {
    name: /reset resource profile/i,
  });
  await trigger.click();
  await expect(dialog).toContainText(/history/i);
  expect(state.resets).toEqual([]);
  const cancel = dialog.getByRole("button", { name: "Cancel", exact: true });
  await expect(cancel).toBeFocused();
  await cancel.click();
  await expect(dialog).toBeHidden();
  expect(state.resets).toEqual([]);

  await trigger.click();
  await dialog.getByRole("button", reset).click();
  await expect(dialog).toBeHidden();
  await expect(
    page.getByText("Memory high-water mark", { exact: true }).locator("+ dd"),
  ).toHaveText(noData);
  await expect(
    history(page).getByRole("rowgroup", { name: "Job 710", exact: true }),
  ).toBeVisible();
  expect(state.resets).toEqual([{ method: "DELETE", csrf: admin.csrf_token }]);
});

test("a non-administrator cannot load the worker pools snapshot", async ({
  page,
}) => {
  const requests: string[] = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    if (pathname === poolsPath) requests.push(pathname);
  });
  await page.goto(workerPoolsUrl);
  await expect(
    page.getByRole("status").filter({ hasText: /only site administrators/i }),
  ).toBeVisible();
  await expect(
    page.getByRole("region", { name: "Pools", exact: true }),
  ).toHaveCount(0);
  expect(requests).toEqual([]);
});

test("worker pool capacity errors are shown rather than interpreted as an empty site", async ({
  page,
}) => {
  await page.route("/ui-api/v1/session", (route) =>
    route.fulfill({ json: admin }),
  );
  await mockWorkerPools(page, { poolsUnavailable: true });
  await page.goto(workerPoolsUrl);

  await expect(
    page.getByRole("region", { name: "Pools", exact: true }).getByRole("alert"),
  ).toBeVisible();
  await expect(page.getByText("No registered pools.")).toHaveCount(0);
});

test("shows overcommit alongside offline pools", async ({ page }) => {
  await page.route("/ui-api/v1/session", (route) =>
    route.fulfill({ json: admin }),
  );
  await mockWorkerPools(page);
  await page.goto(workerPoolsUrl);

  const builders = page.getByRole("region", {
    name: "Pool builders",
    exact: true,
  });
  const capacity = builders.getByRole("table", {
    name: "Capacity and in-flight jobs",
  });
  await expect(capacity.getByText(/^125(?:\.00)?%$/)).toBeVisible();
  const standby = page.getByRole("region", {
    name: "Pool standby",
    exact: true,
  });
  await expect(standby.getByText(/no online workers/i)).toBeVisible();
  await expect(
    standby.getByRole("table", { name: "Capacity and in-flight jobs" }),
  ).toBeVisible();
});

test("flavored builds request the full flavor but read limits from the source package", async ({
  page,
}) => {
  const requests: string[] = [];
  page.on("request", (request) => {
    const path = decodeURIComponent(new URL(request.url()).pathname);
    if (path.endsWith("/resources") || path.endsWith("/resource-policy"))
      requests.push(path);
  });
  await mockPackageResources(page, { pkg: "hello:tools", arch: "aarch64" });
  await page.goto(
    "/package/resources/Factory/hello%3Atools?repository=standard&arch=aarch64",
  );

  await expect(
    page.getByRole("heading", { name: "Actual grant", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("status").filter({ hasText: /read.only/i }),
  ).toBeVisible();
  expect(new Set(requests)).toEqual(
    new Set([buildResourcesPath("hello:tools", "aarch64"), policyPath]),
  );
});
