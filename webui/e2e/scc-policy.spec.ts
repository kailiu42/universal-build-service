import type { Locator, Page } from "@playwright/test";
import type { Schema } from "../src/api/client";
import { authenticated } from "../src/test/fixtures";
import { project } from "../src/test/fixtures/p1";
import { defaultSccPolicy, expect, test } from "./support/mockApi";

const name = "SCC convergence policy";
const meta = "/projects/Factory/meta";
const projectApi = "/ui-api/v1/projects";
const target = "Factory/standard/x86_64";
const seed = { target, producer: "libdemo:bootstrap" };
const configured = {
  mode: "bounded",
  max_waves: 3,
  on_limit: "discard",
  required_local_producers: [seed],
} satisfies Schema["SccPolicyOptions"];
const cleared = { ...configured, required_local_producers: [] };

async function mockPolicy(page: Page, projectName: string) {
  type Options = Schema["SccPolicyOptions"];
  let explicit: Options = {};
  let revision = 0;
  const validator = () => `"policy-${projectName}-r${revision}"`;
  const writes: { etag: string | undefined; body: Options }[] = [];
  await page.route(`${projectApi}/${projectName}/scc-policy`, (route) => {
    const request = route.request();
    if (request.method() === "PUT") {
      const headers = request.headers();
      const etag = headers["if-match"];
      const body = request.postDataJSON() as Options;
      writes.push({ etag, body });
      expect(headers["x-csrf-token"]).toBe(authenticated.csrf_token);
      if (etag !== validator()) {
        return route.fulfill({
          status: 412,
          contentType: "application/problem+json",
          json: {
            type: "about:blank",
            title: "Precondition failed",
            status: 412,
            code: "scc_policy_conflict",
            detail: "The SCC policy was changed by another editor.",
          },
        });
      }
      explicit = body;
      revision++;
    } else if (request.method() !== "GET") {
      return route.fulfill({ status: 405 });
    }
    return route.fulfill({
      json: {
        revision,
        effective_revision: revision,
        explicit,
        effective: { ...defaultSccPolicy, ...explicit },
      },
      headers: { ETag: validator(), "Cache-Control": "private, no-store" },
    });
  });
  return {
    writes,
    replace(options: Options) {
      explicit = options;
      revision++;
    },
  };
}

function policy(page: Page) {
  return page.getByRole("form", { name, exact: true });
}

function producerList(form: Locator) {
  return form.getByRole("group", {
    name: "Required local producers",
    exact: true,
  });
}

function button(container: Locator, name: string) {
  return container.getByRole("button", { name, exact: true });
}

async function confirmWithKeyboard(page: Page, control: Locator) {
  await Promise.all([
    page.waitForEvent("dialog").then(async (dialog) => {
      await dialog.accept();
      expect(dialog.type()).toBe("confirm");
    }),
    control.press("Enter"),
  ]);
}

async function enterText(field: Locator, value: string) {
  await field.press("ControlOrMeta+a");
  await field.pressSequentially(value);
}

async function addRow(group: Locator, producer: string) {
  await button(group, "Add row").press("Enter");
  const targetField = group.getByLabel("Target", { exact: true }).last();
  await expect(targetField).toBeFocused();
  await targetField.press("ArrowDown");
  await expect(targetField).toHaveValue(target);
  await targetField.press("Tab");
  const producerField = group.getByLabel("Producer", { exact: true }).last();
  await expect(producerField).toBeFocused();
  await enterText(producerField, producer);
}

test("edits and clears required local producers by keyboard, and restores defaults across refreshes", async ({
  page,
}) => {
  const server = await mockPolicy(page, "Factory");
  await page.goto("/project/show/Factory");
  await page.getByRole("link", { name: "Meta", exact: true }).press("Enter");
  await expect(page.getByRole("heading", { name, exact: true })).toBeVisible();

  const form = policy(page);
  const mode = form.getByLabel("Mode", { exact: true });
  const waves = form.getByLabel("Maximum waves", { exact: true });
  const onLimit = form.getByLabel("On limit", { exact: true });
  await expect(
    form.getByText("Default", { exact: true }).first(),
  ).toBeVisible();
  await expect(mode).toHaveValue("legacy");
  await expect(waves).toHaveValue("2");
  await expect(onLimit).toHaveValue("held");
  await mode.selectOption(configured.mode);
  await enterText(waves, "3");
  await onLimit.selectOption(configured.on_limit);

  const seeds = producerList(form);
  await addRow(seeds, "temporary");
  await addRow(seeds, seed.producer);
  await button(seeds, "Remove row").first().press("Enter");
  await expect(seeds.getByLabel("Target", { exact: true })).toBeFocused();
  await expect(seeds.getByLabel("Producer", { exact: true })).toHaveValue(
    seed.producer,
  );

  await button(form, "Save SCC policy").press("Enter");
  await expect(form.getByRole("status")).toHaveText("SCC policy saved.");
  expect(server.writes).toEqual([
    { etag: '"policy-Factory-r0"', body: configured },
  ]);

  await page.reload();
  await expect(
    form.getByText("Explicit", { exact: true }).first(),
  ).toBeVisible();
  await expect(mode).toHaveValue("bounded");
  await expect(waves).toHaveValue("3");
  await expect(onLimit).toHaveValue("discard");
  await expect(seeds.getByLabel("Target", { exact: true })).toHaveValue(target);
  await expect(seeds.getByLabel("Producer", { exact: true })).toHaveValue(
    seed.producer,
  );

  await button(seeds, "Set empty list").press("Enter");
  await button(form, "Save SCC policy").press("Enter");
  await expect(form.getByRole("status")).toHaveText("SCC policy saved.");
  await page.reload();
  await expect(seeds.getByText("Explicit · No entries")).toBeVisible();
  await expect(seeds.getByLabel("Producer", { exact: true })).toHaveCount(0);
  await expect(onLimit).toHaveValue("discard");

  await confirmWithKeyboard(page, button(form, "Restore defaults"));
  await expect(form.getByRole("status")).toHaveText("SCC policy saved.");
  await expect(form.getByText("Explicit", { exact: true })).toHaveCount(0);
  expect(server.writes).toEqual([
    { etag: '"policy-Factory-r0"', body: configured },
    { etag: '"policy-Factory-r1"', body: cleared },
    { etag: '"policy-Factory-r2"', body: {} },
  ]);

  await page.reload();
  await expect(mode).toHaveValue("legacy");
  await expect(waves).toHaveValue("2");
  await expect(onLimit).toHaveValue("held");
  await expect(
    form.getByText("Default", { exact: true }).first(),
  ).toBeVisible();
  await expect(seeds.getByText("Default · No entries")).toBeVisible();
  await expect(seeds.getByLabel("Producer", { exact: true })).toHaveCount(0);
});

test("keeps SCC policy values and validators isolated when navigating between projects", async ({
  page,
}) => {
  const factory = await mockPolicy(page, "Factory");
  const base = await mockPolicy(page, "Base");
  factory.replace({ mode: "observe" });
  await page.route(
    (url) => url.pathname === projectApi,
    (route) =>
      route.fulfill({
        json: {
          items: [
            { name: "Factory", title: project.title },
            { name: "Base", title: "Base distribution" },
          ],
          next_cursor: null,
        },
      }),
  );
  await page.route(`${projectApi}/Base`, (route) =>
    route.fulfill({
      json: { ...project, name: "Base", title: "Base distribution" },
    }),
  );

  const form = policy(page);
  const mode = form.getByLabel("Mode", { exact: true });
  async function openProject(name: string) {
    await page
      .getByRole("navigation", { name: "Site", exact: true })
      .getByRole("link", { name: "Projects", exact: true })
      .press("Enter");
    await page.getByRole("link", { name, exact: true }).press("Enter");
    await page.getByRole("link", { name: "Meta", exact: true }).press("Enter");
  }

  await page.goto(meta);
  await expect(mode).toHaveValue("observe");
  await openProject("Base");
  await expect(mode).toHaveValue("legacy");
  await expect(
    form.getByText("Default", { exact: true }).first(),
  ).toBeVisible();
  await mode.selectOption("bounded");
  await button(form, "Save SCC policy").press("Enter");
  await expect(form.getByRole("status")).toHaveText("SCC policy saved.");
  expect(base.writes).toEqual([
    { etag: '"policy-Base-r0"', body: { mode: "bounded" } },
  ]);

  await openProject("Factory");
  await expect(mode).toHaveValue("observe");
  expect(factory.writes).toEqual([]);
});

test("shows a project's SCC policy without controls that can write for a read-only project", async ({
  page,
}) => {
  const server = await mockPolicy(page, "Factory");
  server.replace({ mode: "observe", required_local_producers: [seed] });
  await page.route(`${projectApi}/Factory`, (route) =>
    route.fulfill({
      json: {
        ...project,
        permissions: { ...project.permissions, edit_meta: false },
      },
    }),
  );
  await page.goto(meta);
  await expect(page.getByRole("heading", { name, exact: true })).toBeVisible();
  const form = policy(page);
  const mode = form.getByLabel("Mode", { exact: true });
  await expect(mode).toHaveValue("observe");
  await expect(mode).toBeDisabled();
  const waves = form.getByLabel("Maximum waves", { exact: true });
  await expect(waves).not.toBeEditable();
  await expect(
    form.getByText("Explicit", { exact: true }).first(),
  ).toBeVisible();
  await expect(button(form, "Save SCC policy")).toHaveCount(0);
  await expect(button(form, "Restore defaults")).toHaveCount(0);
  const seeds = producerList(form);
  await expect(seeds.getByLabel("Target", { exact: true })).toBeDisabled();
  const producer = seeds.getByLabel("Producer", { exact: true });
  await expect(producer).toHaveValue(seed.producer);
  await expect(producer).not.toBeEditable();
  for (const action of [
    "Add row",
    "Remove row",
    "Set empty list",
    "Use default",
  ])
    await expect(button(seeds, action)).toHaveCount(0);
  await waves.press("Enter");
  await expect(waves).toHaveValue("2");
  expect(server.writes).toEqual([]);
});

test("preserves the SCC draft on conflict, then reloads and writes with the latest validator", async ({
  page,
}) => {
  const server = await mockPolicy(page, "Factory");
  await page.goto(meta);
  const form = policy(page);
  const mode = form.getByLabel("Mode", { exact: true });
  const waves = form.getByLabel("Maximum waves", { exact: true });
  const save = button(form, "Save SCC policy");
  await expect(mode).toHaveValue("legacy");
  await mode.selectOption("bounded");
  server.replace({ mode: "observe", max_waves: 4 });
  await save.press("Enter");
  await expect(form.getByRole("alert")).toBeVisible();
  await expect(mode).toHaveValue("bounded");
  await expect(save).toBeDisabled();
  expect(server.writes).toEqual([
    { etag: '"policy-Factory-r0"', body: { mode: "bounded" } },
  ]);

  await confirmWithKeyboard(page, button(form, "Reload policy"));
  await expect(mode).toHaveValue("observe");
  await expect(waves).toHaveValue("4");
  await expect(form.getByRole("alert")).toHaveCount(0);
  await enterText(waves, "5");
  await save.press("Enter");
  await expect(form.getByRole("status")).toHaveText("SCC policy saved.");
  expect(server.writes).toEqual([
    { etag: '"policy-Factory-r0"', body: { mode: "bounded" } },
    { etag: '"policy-Factory-r1"', body: { mode: "observe", max_waves: 5 } },
  ]);
});
