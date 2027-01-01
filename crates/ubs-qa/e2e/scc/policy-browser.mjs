// Observe requests from the real settings editor. Never write through page.request.
import { createRequire } from "node:module";

const { chromium, expect } = createRequire(
  new URL("../../../../webui/package.json", import.meta.url),
)("@playwright/test");

const title = "SCC convergence policy";
const scalars = {
  mode: "Mode",
  max_waves: "Maximum waves",
  on_limit: "On limit",
  equivalence: "Equivalence",
  scope: "Scope",
};
const lists = {
  internal_edges: "Internal edges",
  downstream_edges: "Downstream edges",
  required_local_producers: "Required local producers",
};

function scalar(form, field) {
  return form.getByRole(field === "max_waves" ? "spinbutton" : "combobox", {
    name: scalars[field],
    exact: true,
  });
}

function group(form, field) {
  return form.getByRole("group", { name: lists[field], exact: true });
}

function rowAt(list, index) {
  return list.getByRole("group", { name: `Entry ${index + 1}`, exact: true });
}

function rowControls(row, field) {
  return {
    target: row.getByRole("combobox", { name: "Target", exact: true }),
    producer: row.getByRole("textbox", { name: "Producer", exact: true }),
    ...(field === "required_local_producers"
      ? {}
      : {
          binary: row.getByRole("textbox", { name: "Binary", exact: true }),
          consumer: row.getByRole("textbox", { name: "Consumer", exact: true }),
        }),
  };
}

async function readEditor(form, document) {
  const revisions = form.getByText(/^Revision \d+ · Effective revision \d+$/, { exact: false });
  await expect(revisions).toHaveText(
    `Revision ${document.revision} · Effective revision ${document.effective_revision}`,
  );
  const [, revision, effectiveRevision] = (await revisions.innerText()).match(
    /^Revision (\d+) · Effective revision (\d+)$/,
  );
  const explicit = {};
  const effective = {};
  for (const field of Object.keys(scalars)) {
    const input = scalar(form, field);
    await expect(input).toHaveValue(String(document.effective[field]));
    const marker = input.locator("../..").locator("p").first();
    await expect(marker).toHaveText(
      new RegExp(`^${Object.hasOwn(document.explicit, field) ? "Explicit" : "Default"}(?: ·|$)`),
    );
    const value = await input.inputValue();
    effective[field] = field === "max_waves" ? Number(value) : value;
    if ((await marker.innerText()).startsWith("Explicit")) explicit[field] = effective[field];
  }
  for (const field of Object.keys(lists)) {
    const list = group(form, field);
    const marker = list.locator(":scope > p").first();
    const rows = document.effective[field];
    await expect(marker).toHaveText(
      `${Object.hasOwn(document.explicit, field) ? "Explicit" : "Default"}${
        rows.length ? "" : " · No entries"
      }`,
    );
    await expect(list.getByRole("group", { name: /^Entry \d+$/ })).toHaveCount(rows.length);
    effective[field] = [];
    for (const [index, expected] of rows.entries()) {
      const observed = {};
      for (const [key, input] of Object.entries(rowControls(rowAt(list, index), field))) {
        await expect(input).toHaveValue(expected[key]);
        observed[key] = await input.inputValue();
      }
      effective[field].push(observed);
    }
    if ((await marker.innerText()).startsWith("Explicit")) explicit[field] = effective[field];
  }
  return { revision: Number(revision), effective_revision: Number(effectiveRevision), explicit, effective };
}

async function edit(form, explicit, oldEffective) {
  for (const field of Object.keys(scalars)) {
    if (!Object.hasOwn(explicit, field)) continue;
    const input = scalar(form, field);
    const value = String(explicit[field]);
    if (explicit[field] === oldEffective[field]) {
      await input.locator("../..").getByRole("button", { name: "Use explicit value" }).press("Enter");
    } else if (field === "max_waves") {
      await input.fill(value);
    } else {
      await input.selectOption(value);
    }
    await expect(input).toHaveValue(value);
  }
  for (const field of Object.keys(lists)) {
    if (!Object.hasOwn(explicit, field)) continue;
    const list = group(form, field);
    if (explicit[field].length === 0) {
      await list.getByRole("button", { name: "Set empty list" }).press("Enter");
    }
    for (const [index, values] of explicit[field].entries()) {
      await list.getByRole("button", { name: "Add row" }).press("Enter");
      for (const [key, input] of Object.entries(rowControls(rowAt(list, index), field))) {
        if (key === "target") await input.selectOption(values[key]);
        else await input.fill(values[key]);
      }
    }
  }
}

async function observe(response, form) {
  if (response.status() !== 200) return { status: response.status() };
  const doc = await response.json();
  const headers = await response.headersArray();
  return {
    status: response.status(),
    etags: headers.filter(({ name }) => name.toLowerCase() === "etag").map(({ value }) => value),
    cache_control: await response.headerValue("cache-control"),
    content_type: await response.headerValue("content-type"),
    document: doc,
    shown: await readEditor(form, doc),
  };
}

async function capture({ base_url, storage_state, project, operation, explicit }) {
  const browser = await chromium.launch({ timeout: 15_000 });
  try {
    const page = await browser.newPage({ baseURL: base_url, storageState: storage_state });
    page.setDefaultTimeout(15_000);
    const origin = new URL(base_url).origin;
    const path = `/projects/${project}/meta`;
    const apiPath = `/ui-api/v1/projects/${project}/scc-policy`;
    const observeMethod = (method) => page.waitForResponse((response) => {
      const url = new URL(response.url());
      return url.origin === origin && decodeURIComponent(url.pathname) === apiPath &&
        response.request().method() === method;
    });
    const [loaded, navigation] = await Promise.all([
      observeMethod("GET"),
      page.goto(`/projects/${encodeURIComponent(project)}/meta`),
    ]);
    const url = new URL(page.url());
    if (!navigation?.ok() || url.origin !== origin || decodeURIComponent(url.pathname) !== path) {
      throw new Error("settings page navigation failed");
    }
    const heading = page.getByRole("heading", { name: title, exact: true });
    await expect(heading).toBeVisible();
    const form = page.getByRole("form", { name: title, exact: true });
    const read = await observe(loaded, form);
    const result = { path: decodeURIComponent(url.pathname), read };
    if (operation === "read" || read.status !== 200) return result;
    if (operation === "set") await edit(form, explicit, read.document.effective);
    const button = form.getByRole("button", {
      name: operation === "set" ? "Save SCC policy" : "Restore defaults",
      exact: true,
    });
    await expect(button).toBeEnabled();
    const confirm = async () => {
      const dialog = await page.waitForEvent("dialog");
      if (dialog.type() !== "confirm" || !dialog.message().startsWith("Restore all SCC settings")) {
        await dialog.dismiss();
        throw new Error("unexpected restore confirmation");
      }
      await dialog.accept();
      return true;
    };
    const [saved, confirmed] = await Promise.all([
      observeMethod("PUT"),
      operation === "reset" ? confirm() : false,
      button.press("Enter"),
    ]);
    if (saved.status() === 200) {
      await expect(form.getByRole("status").filter({ hasText: "SCC policy saved." })).toBeVisible();
    }
    const request = saved.request();
    result.write = {
      ...await observe(saved, form),
      if_match: await request.headerValue("if-match"),
      explicit: request.postDataJSON(),
      confirmed,
    };
    return result;
  } finally {
    await browser.close();
  }
}

try {
  let input = "";
  process.stdin.setEncoding("utf8");
  for await (const chunk of process.stdin) input += chunk;
  process.stdout.write(JSON.stringify(await capture(JSON.parse(input))));
} catch {
  // Playwright exceptions can include response bodies or traces from the private lab.
  process.stderr.write("SCC settings browser capture failed\n");
  process.exitCode = 1;
}
