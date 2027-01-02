import type { Page } from "@playwright/test";
import type { Schema } from "../src/api/client";
import { authenticated } from "../src/test/fixtures";
import { flagBaseline, packageList, pkg } from "../src/test/fixtures/p1";
import { checkA11y, expect, test } from "./support/mockApi";

const projectApi = "/ui-api/v1/projects/Factory";
const packageApi = `${projectApi}/packages/hello`;
const packageOverview = "/package/show/Factory/hello";
const packageFlags = "/package/flags/Factory/hello";

const packageRule = { kind: "build", state: "disable" } as const;

async function mockPackageFlags(
  page: Page,
  {
    missingPrecondition = false,
    beforeWrite,
  }: { missingPrecondition?: boolean; beforeWrite?: Promise<void> } = {},
) {
  let rules: Schema["BuildRules"] = { flags: [] };
  let version = 1;
  let baseline: Schema["ProjectFlagBaseline"] = flagBaseline;
  const writes: { etag: string | undefined; body: Schema["BuildRules"] }[] = [];
  await page.route(`${projectApi}/flag-baseline`, (route) =>
    route.fulfill({ json: baseline }),
  );
  await page.route(`${packageApi}/flags`, async (route) => {
    const request = route.request();
    if (request.method() === "PUT") {
      const headers = request.headers();
      expect(headers["x-csrf-token"]).toBe(authenticated.csrf_token);
      const body = request.postDataJSON() as Schema["BuildRules"];
      const etag = headers["if-match"];
      writes.push({ etag, body });
      await beforeWrite;
      if (missingPrecondition) {
        return route.fulfill({
          status: 428,
          contentType: "application/problem+json",
          json: {
            type: "about:blank",
            status: 428,
            title: "Missing If-Match",
            code: "precondition_required",
          },
        });
      }
      if (etag !== `"package-${version}"`) {
        return route.fulfill({
          status: 412,
          contentType: "application/problem+json",
          json: {
            type: "about:blank",
            status: 412,
            title: "Precondition failed",
            code: "precondition_failed",
          },
        });
      }
      rules = body;
      version++;
    }
    return route.fulfill({
      json: rules,
      headers: { ETag: `"package-${version}"` },
    });
  });
  return {
    writes,
    changeBaseline(arch?: string) {
      baseline = {
        ...baseline,
        version: "baseline-v2",
        targets: baseline.targets.map((target) =>
          arch !== undefined && target.arch !== arch
            ? target
            : {
                ...target,
                check: {
                  state: "disable",
                  source: "project",
                  repository: target.repository,
                  arch: target.arch,
                },
              },
        ),
      };
    },
    replace(flags: Schema["BuildRule"][]) {
      rules = { flags };
      version++;
    },
  };
}

test("rechecks a changed project baseline before writing with the unchanged package tag", async ({
  page,
}) => {
  const state = await mockPackageFlags(page);
  await page.goto(packageFlags);
  await page.getByRole("button", { name: "Edit flags" }).click();
  const check = page.getByRole("combobox", {
    name: "Check for All",
    exact: true,
  });
  const save = page.getByRole("button", { name: "Save flags" });
  await check.selectOption("enable");
  state.changeBaseline();
  await save.click();
  const confirm = page.getByRole("button", {
    name: "Confirm updated inherited values",
  });
  await expect(confirm).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(check).toHaveValue("enable");
  expect(state.writes).toEqual([]);
  await confirm.click();
  await save.click();
  await expect(page.getByText("Flags saved")).toBeVisible();
  expect(state.writes).toEqual([
    {
      etag: '"package-1"',
      body: {
        flags: [
          { kind: "check", state: "enable", repository: null, arch: null },
        ],
      },
    },
  ]);
});

test("keeps the Check draft and blocks saving after a 428", async ({
  page,
}) => {
  const state = await mockPackageFlags(page, { missingPrecondition: true });
  await page.goto(packageFlags);
  await page.getByRole("button", { name: "Edit flags" }).click();
  const check = page.getByRole("combobox", {
    name: "Check for All",
    exact: true,
  });
  await check.selectOption("disable");
  const save = page.getByRole("button", { name: "Save flags" });
  await save.click();
  await expect(
    page.getByRole("button", { name: "Reload latest flags" }),
  ).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(check).toHaveValue("disable");
  expect(state.writes).toHaveLength(1);
});

function buildTarget(page: Page) {
  return page
    .getByRole("row", { name: /^standard \/ x86_64/ })
    .getByRole("cell")
    .first();
}

test("persists Check disable, enable, and inherit without changing other package rules", async ({
  page,
}) => {
  const state = await mockPackageFlags(page);
  state.changeBaseline("aarch64");
  await page.goto(packageOverview);
  const tab = page
    .getByRole("navigation", { name: "Package", exact: true })
    .getByRole("link", { name: "Flags", exact: true });
  await expect(tab).toHaveAttribute("href", packageFlags);
  await tab.press("Enter");
  await expect(page).toHaveURL(packageFlags);
  await expect(
    page.getByRole("heading", { name: "Package Flags", exact: true }),
  ).toBeVisible();
  await expect(buildTarget(page)).toContainText(
    "Effective: Enabled (Project · All)",
  );
  await expect(
    page.getByText("Project inheritance version: baseline-v2"),
  ).toBeVisible();
  await expect(
    page.getByText("Effective: Enabled (Configuration)"),
  ).toBeVisible();
  await expect(
    page.getByText("Effective: Unknown (Unavailable)"),
  ).toBeVisible();
  await expect(
    page.getByText(
      "Changes to Check apply only to newly created jobs and do not trigger automatic rebuilds.",
      { exact: false },
    ),
  ).toBeVisible();

  async function reloadFlags() {
    const get = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === `${packageApi}/flags` &&
        response.request().method() === "GET",
    );
    await page.reload();
    expect((await get).ok()).toBe(true);
  }
  const target = (arch: string) =>
    page.getByRole("row", { name: new RegExp(`^standard / ${arch}`) });
  await expect(target("x86_64")).toContainText("Final: Enabled (Default)");
  await expect(target("aarch64")).toContainText(
    "Final: Disabled (Project · standard / aarch64)",
  );

  const edit = page.getByRole("button", { name: "Edit flags" });
  const save = page.getByRole("button", { name: "Save flags" });
  const all = page.getByRole("combobox", {
    name: "Build for All",
    exact: true,
  });
  const repository = page.getByRole("combobox", {
    name: "Publish for Repository standard",
    exact: true,
  });
  const architecture = page.getByRole("combobox", {
    name: "Debuginfo for Architecture x86_64",
    exact: true,
  });
  const check = page.getByRole("combobox", {
    name: "Check for All",
    exact: true,
  });
  const otherRules = [
    { ...packageRule, repository: null, arch: null },
    {
      kind: "publish",
      state: "disable",
      repository: "standard",
      arch: null,
    },
    {
      kind: "debuginfo",
      state: "enable",
      repository: null,
      arch: "x86_64",
    },
  ] satisfies Schema["BuildRule"][];
  await edit.press("Enter");
  await all.press("ArrowDown");
  await expect(all).toHaveValue("disable");
  await repository.selectOption("disable");
  await architecture.selectOption("enable");

  for (const [index, choice] of (
    ["disable", "enable", "inherit"] as const
  ).entries()) {
    if (index > 0) {
      await edit.press("Enter");
      await expect(check).toHaveValue(index === 1 ? "disable" : "enable");
      await expect(all).toHaveValue("disable");
      await expect(repository).toHaveValue("disable");
      await expect(architecture).toHaveValue("enable");
    }
    await check.selectOption(choice);
    await save.press("Enter");
    await expect(page.getByText("Flags saved")).toBeVisible();
    await expect(edit).toBeFocused();
    const flags =
      choice === "inherit"
        ? otherRules
        : [
            ...otherRules,
            { kind: "check", state: choice, repository: null, arch: null },
          ];
    expect(state.writes).toHaveLength(index + 1);
    expect(state.writes[index]).toEqual({
      etag: `"package-${index + 1}"`,
      body: { flags: expect.arrayContaining(flags) },
    });
    expect(state.writes[index]?.body.flags).toHaveLength(flags.length);

    await reloadFlags();
    await expect(buildTarget(page)).toContainText(
      "Effective: Disabled (Package · All)",
    );
    if (choice === "inherit") {
      await expect(target("x86_64")).toContainText("Final: Enabled (Default)");
      await expect(target("aarch64")).toContainText(
        "Final: Disabled (Project · standard / aarch64)",
      );
    } else {
      for (const arch of ["x86_64", "aarch64"]) {
        await expect(target(arch)).toContainText(
          `Final: ${choice === "enable" ? "Enabled" : "Disabled"} (Package · All)`,
        );
      }
    }
  }
});

test("blocks switching packages until the pending flag edit is saved", async ({
  page,
}) => {
  const other = { ...pkg, name: "widgets", title: "Widgets" };
  const otherApi = `${projectApi}/packages/${other.name}`;
  const writes: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (request.method() === "PUT" && path.endsWith("/flags"))
      writes.push(path);
  });
  let releaseWrite!: () => void;
  const pendingWrite = new Promise<void>((resolve) => {
    releaseWrite = resolve;
  });
  const state = await mockPackageFlags(page, {
    beforeWrite: pendingWrite,
  });
  await page.route(
    (url) => url.pathname === `${projectApi}/packages`,
    (route) =>
      route.fulfill({
        json: packageList(new URL(route.request().url()).searchParams, [
          pkg,
          other,
        ]),
      }),
  );
  await page.route(otherApi, (route) => route.fulfill({ json: other }));
  await page.route(`${otherApi}/flags`, (route) =>
    route.fulfill({ json: { flags: [] }, headers: { ETag: '"widgets-1"' } }),
  );

  await page.goto(packageFlags);
  const project = page
    .getByRole("navigation", { name: "Breadcrumb" })
    .getByRole("link", { name: "Factory", exact: true });
  const blocked = page.getByText(
    "Save or cancel your flag edits before switching packages.",
    { exact: true },
  );
  const check = page.getByRole("combobox", {
    name: "Check for All",
    exact: true,
  });
  await page.getByRole("button", { name: "Edit flags" }).click();
  await check.selectOption("disable");
  await project.click();
  await expect(blocked).toBeVisible();
  await expect(page).toHaveURL(packageFlags);
  await expect(check).toHaveValue("disable");
  expect(writes).toEqual([]);

  const put = page.waitForRequest(
    (request) =>
      request.method() === "PUT" &&
      new URL(request.url()).pathname === `${packageApi}/flags`,
  );
  try {
    await page.getByRole("button", { name: "Save flags" }).click();
    await put;
    await expect(page.getByRole("button", { name: "Saving…" })).toBeDisabled();
    await project.click();
    await expect(blocked).toBeVisible();
    await expect(page).toHaveURL(packageFlags);
    await expect(check).toHaveValue("disable");
  } finally {
    releaseWrite();
  }
  await expect(page.getByText("Flags saved")).toBeVisible();
  expect(state.writes).toEqual([
    {
      etag: '"package-1"',
      body: {
        flags: [
          { kind: "check", state: "disable", repository: null, arch: null },
        ],
      },
    },
  ]);

  await project.click();
  await page.getByRole("link", { name: other.name, exact: true }).click();
  await page
    .getByRole("navigation", { name: "Package", exact: true })
    .getByRole("link", { name: "Flags", exact: true })
    .click();
  await expect(page).toHaveURL(`/package/flags/Factory/${other.name}`);
  await page.getByRole("button", { name: "Edit flags" }).click();
  await expect(check).toHaveValue("inherit");
  expect(writes).toEqual([`${packageApi}/flags`]);
});

test("shows effective package flags without edit controls for a read-only package", async ({
  page,
}) => {
  const state = await mockPackageFlags(page);
  await page.route(packageApi, (route) =>
    route.fulfill({
      json: { ...pkg, permissions: { ...pkg.permissions, edit_meta: false } },
    }),
  );
  await page.goto(packageFlags);
  await expect(page.getByText("Flags are read-only")).toBeVisible();
  await expect(buildTarget(page)).toContainText(
    "Effective: Enabled (Project · All)",
  );
  await expect(page.getByRole("button", { name: "Edit flags" })).toHaveCount(0);
  await expect(
    page.getByRole("combobox", { name: "Build for All" }),
  ).toHaveCount(0);
  expect(state.writes).toEqual([]);
  await checkA11y(page);
});

test("a stale package save keeps the draft until the user reloads the latest flags", async ({
  page,
}) => {
  const state = await mockPackageFlags(page);
  await page.goto(packageFlags);
  const edit = page.getByRole("button", { name: "Edit flags" });
  const save = page.getByRole("button", { name: "Save flags" });
  const draft = page.getByRole("combobox", {
    name: "Build for standard / x86_64",
    exact: true,
  });
  await edit.press("Enter");
  await draft.selectOption("enable");
  state.replace([packageRule]);
  await save.press("Enter");
  const conflict = page.getByRole("alert").filter({ hasText: "Save conflict" });
  await expect(conflict).toBeFocused();
  await expect(draft).toHaveValue("enable");
  await expect(save).toBeDisabled();
  await conflict
    .getByRole("button", { name: "Reload latest flags" })
    .press("Enter");
  await expect(buildTarget(page)).toContainText(
    "Effective: Disabled (Package · All)",
  );
  await expect(edit).toBeFocused();
  await expect(draft).toHaveCount(0);
  expect(state.writes).toHaveLength(1);
  expect(state.writes[0]?.etag).toBe('"package-1"');
});
