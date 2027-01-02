import { readFile } from "node:fs/promises";
import type { Page } from "@playwright/test";
import { checkA11y, expect, test } from "./support/mockApi";
import {
  forbiddenRpm,
  missingRpm,
  mockRepositoryBinaries,
  originalRpm,
  repositoriesUrl,
  repositoryBinaries,
  repositoryBinariesUrl,
} from "./support/repositoryBinaries";

const binariesUrl = repositoryBinariesUrl("x86_64");
const names = repositoryBinaries.map(({ filename }) => filename);

function table(page: Page) {
  return page.getByRole("table", { name: "Repository binaries", exact: true });
}

function hasLocation(path: string, query: string | null = null) {
  return (url: URL) =>
    decodeURIComponent(url.pathname) === path &&
    url.searchParams.get("q") === query;
}

test.beforeEach(async ({ page }) => {
  await mockRepositoryBinaries(page);
});

test("opens a repository target without any source packages and bounds rendered rows", async ({
  page,
}) => {
  await page.goto(repositoriesUrl);
  await page
    .getByRole("link", { name: "Binaries: standard x86_64", exact: true })
    .press("Enter");
  await expect(page).toHaveURL(hasLocation(binariesUrl));
  await expect(
    page
      .getByRole("navigation", { name: "Project", exact: true })
      .getByRole("link", { name: "Repositories & Flags" }),
  ).toHaveAttribute("aria-current", "page");

  const rows = table(page).getByRole("rowheader");
  const pagination = page.getByRole("navigation", {
    name: "Binaries pagination",
  });
  const perPage = pagination.getByRole("combobox", { name: "Per page" });
  await expect(perPage).toHaveValue("50");
  await expect(pagination.getByRole("status")).toHaveText("1–50 of 2600");
  await expect(rows).toHaveText(names.slice(0, 50));
  await checkA11y(page);

  await expect(perPage.getByRole("option").last()).toHaveText("100");
  await perPage.selectOption("100");
  await expect(rows).toHaveText(names.slice(0, 100));
  const pageNumber = pagination.getByRole("spinbutton", { name: "Page" });
  await pageNumber.fill("26");
  await pageNumber.press("Enter");
  await expect(rows).toHaveText(names.slice(2500));
  await expect(pagination.getByRole("status")).toHaveText("2501–2600 of 2600");
  await expect(pagination.getByRole("button", { name: "Next" })).toBeDisabled();

  // The filter still spans many pages, so clamping alone would not return page 1.
  await page
    .getByRole("searchbox", { name: "Filter files" })
    .fill(".NOARCH.RPM");
  await expect(rows).toHaveText(
    names.filter((name) => name.endsWith(".noarch.rpm")).slice(0, 100),
  );
  await expect(pageNumber).toHaveValue("1");
});

test("shares a literal filename filter by URL, restores it on load, and clears it", async ({
  page,
}) => {
  await page.goto(binariesUrl);
  const filter = page.getByRole("searchbox", { name: "Filter files" });
  const rows = table(page).getByRole("rowheader");
  const query = "libstdc++6-14.2.0~RC1";
  await filter.pressSequentially(query);
  await expect(page).toHaveURL(hasLocation(binariesUrl, query));
  await expect(rows).toHaveText([originalRpm.filename]);
  await page.reload();
  await expect(filter).toHaveValue(query);
  await expect(rows).toHaveText([originalRpm.filename]);

  await filter.fill("no-such-package");
  await expect(page).toHaveURL(hasLocation(binariesUrl, "no-such-package"));
  await expect(page.getByText("No files match your filter.")).toBeVisible();
  await expect(rows).toHaveCount(0);
  await page.getByRole("button", { name: "Clear filter" }).click();
  await expect(page).toHaveURL(hasLocation(binariesUrl));
  await expect(filter).toHaveValue("");
  await expect(filter).toBeFocused();
  await expect(rows).toHaveText(names.slice(0, 50));
});

test("downloads an encoded + filename without changing its original name or bytes", async ({
  page,
}) => {
  await page.goto(`${binariesUrl}?q=libstdc%2B%2B6`);
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    table(page)
      .getByRole("button", { name: `Download ${originalRpm.filename}` })
      .click(),
  ]);
  expect(download.suggestedFilename()).toBe(originalRpm.filename);
  expect(await readFile(await download.path())).toEqual(originalRpm.body);
});

test("reports forbidden and missing downloads without saving error documents", async ({
  page,
}) => {
  await page.goto(binariesUrl);
  const downloads: string[] = [];
  page.on("download", (download) =>
    downloads.push(download.suggestedFilename()),
  );
  for (const [filename, message] of [
    [forbiddenRpm, "You do not have permission to download this file."],
    [missingRpm, "This file is no longer available."],
  ]) {
    const row = table(page)
      .getByRole("row")
      .filter({
        has: page.getByRole("rowheader", { name: filename, exact: true }),
      });
    await row.getByRole("button", { name: `Download ${filename}` }).click();
    await expect(row.getByRole("status")).toContainText(
      `${filename}: Could not download. ${message}`,
    );
  }
  expect(downloads).toEqual([]);
});

test("distinguishes an empty configured target from an invalid architecture", async ({
  page,
}) => {
  await page.goto(repositoriesUrl);
  await page
    .getByRole("link", { name: "Binaries: standard aarch64", exact: true })
    .click();
  await expect(page).toHaveURL(hasLocation(repositoryBinariesUrl("aarch64")));
  await expect(
    page.getByText("No binaries are available for this repository."),
  ).toBeVisible();
  await expect(table(page)).toHaveCount(0);

  await page.goto(repositoryBinariesUrl("riscv64"));
  await expect(
    page.getByRole("heading", { name: "Page Not Found" }),
  ).toBeVisible();
  await expect(table(page)).toHaveCount(0);
});
