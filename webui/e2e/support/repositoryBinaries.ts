import type { Page, Route } from "@playwright/test";
import type { Schema } from "../../src/api/client";
import { packageList, project } from "../../src/test/fixtures/p1";

const projectName = "openSUSE:Leap:16.0:Verify:bootstrap";
const repository = "standard";
const projectApi = `/ui-api/v1/projects/${projectName}`;
export const repositoriesUrl = `/repositories/${projectName}`;
export const repositoryBinariesUrl = (arch: string) =>
  `${repositoriesUrl}/${repository}/${arch}/binaries`;
const binariesApi = (arch: string) =>
  `${projectApi}/repositories/${repository}/${arch}/binaries`;

export const originalRpm = {
  filename: "libstdc++6-14.2.0~rc1-160000.1.1.x86_64.rpm",
  body: Buffer.from([0xed, 0xab, 0xee, 0xdb, 0, 0xff, 0x80]),
};
export const forbiddenRpm = "aaa_base-16.0-160000.1.1.x86_64.rpm";
export const missingRpm = "acl-lang-2.3.2-160000.1.1.noarch.rpm";

const packageNames = [
  "bash",
  "binutils",
  "coreutils",
  "curl",
  "dbus",
  "diffutils",
  "filesystem",
  "findutils",
  "gcc",
  "glibc",
  "grep",
  "gzip",
  "libarchive",
  "libcap",
  "libgcrypt",
  "libselinux",
  "ncurses",
  "openssl",
  "pam",
  "python311",
  "readline",
  "rpm",
  "sed",
  "systemd",
  "tar",
  "util-linux",
  "xz",
  "zlib",
  "zypper",
];

export const repositoryBinaries: Schema["BuildBinary"][] = [
  { filename: forbiddenRpm, size: 82_432, mtime: 1790000000 },
  {
    filename: originalRpm.filename,
    size: originalRpm.body.length,
    mtime: 1790000010,
  },
  { filename: missingRpm, size: 31_504, mtime: 1790000020 },
  ...Array.from({ length: 2597 }, (_, i) => {
    const name = packageNames[i % packageNames.length];
    const variant = Math.floor(i / packageNames.length);
    const release = 1 + Math.floor(variant / 2);
    const lang = variant % 2 === 0;
    const subpackage = lang ? `${name}-lang` : name;
    const arch = lang ? "noarch" : "x86_64";
    return {
      filename: `${subpackage}-2.1-160000.${release}.1.${arch}.rpm`,
      size: 16_384 + i * 1024,
      mtime: 1790000030 + i * 60,
    };
  }),
].sort(
  (a, b) => Number(a.filename > b.filename) - Number(a.filename < b.filename),
);

function problem(route: Route, status: number, code: string, title: string) {
  return route.fulfill({
    status,
    contentType: "application/problem+json",
    json: { type: "about:blank", status, code, title },
  });
}

export async function mockRepositoryBinaries(page: Page) {
  const x86 = binariesApi("x86_64");
  await page.route(
    (url) => decodeURIComponent(url.pathname) === projectApi,
    (route) =>
      route.fulfill({
        json: { ...project, name: projectName, title: "Leap 16.0 bootstrap" },
      }),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === `${projectApi}/packages`,
    (route) =>
      route.fulfill({
        json: packageList(new URL(route.request().url()).searchParams, []),
      }),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === x86,
    (route) => route.fulfill({ json: repositoryBinaries }),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === binariesApi("aarch64"),
    (route) => route.fulfill({ json: [] }),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === binariesApi("riscv64"),
    (route) => problem(route, 404, "not_found", "Build target not found"),
  );
  await page.route(
    (url) => {
      const slash = url.pathname.lastIndexOf("/");
      return (
        decodeURIComponent(url.pathname.slice(0, slash)) === x86 &&
        url.pathname.slice(slash + 1) ===
          encodeURIComponent(originalRpm.filename)
      );
    },
    (route) =>
      route.fulfill({
        body: originalRpm.body,
        contentType: "application/x-rpm",
      }),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === `${x86}/${forbiddenRpm}`,
    (route) =>
      problem(route, 403, "download_binary_no_permission", "Permission denied"),
  );
  await page.route(
    (url) => decodeURIComponent(url.pathname) === `${x86}/${missingRpm}`,
    (route) => problem(route, 404, "not_found", "Not found"),
  );
}
