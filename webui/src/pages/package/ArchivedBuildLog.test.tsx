import { QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { queryClient, sessionOptions, type Schema } from "../../api/client";
import { createAppRouter } from "../../router";
import { anonymous } from "../../test/fixtures";
import { server } from "../../test/server";

const route = "/package/live_build_log/Factory/hello%3Adebug/standard/x86_64";
const target =
  "/ui-api/v1/projects/Factory/packages/:package/repositories/standard/x86_64";
const archive = `${target}/jobs/42/attempts/0/log`;

beforeEach(() => {
  for (const [property, size] of [
    ["clientWidth", 640],
    ["clientHeight", 240],
  ] as const) {
    const original = Object.getOwnPropertyDescriptor(
      Element.prototype,
      property,
    )!.get!;
    vi.spyOn(Element.prototype, property, "get").mockImplementation(function (
      this: Element,
    ) {
      return this.classList.contains("log-viewport")
        ? size
        : original.call(this);
    });
  }
});

afterEach(() => {
  vi.restoreAllMocks();
});

function openArchive() {
  queryClient.setQueryData(sessionOptions.queryKey, anonymous);
  const router = createAppRouter(
    createMemoryHistory({ initialEntries: [`${route}?jobId=42&attempt=0`] }),
  );
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { router, user: userEvent.setup() };
}

function archivedPage(
  start_offset: number,
  end_offset: number,
  text: string,
): Schema["BuildLog"] {
  return {
    state: "archived",
    attempt: 0,
    start_offset,
    end_offset,
    text,
    truncated_before: start_offset !== 0,
    job: { code: null, details: null, worker: null, started_at: null },
  };
}

test("automatically loads the exact flavored attempt by byte cursor, not text length", async () => {
  const offsets: string[] = [];
  const currentRequests: string[] = [];
  server.use(
    http.get(archive, ({ params, request }) => {
      expect(params.package).toBe("hello:debug");
      const offset = new URL(request.url).searchParams.get("offset")!;
      offsets.push(offset);
      switch (offset) {
        case "0":
          return HttpResponse.json(archivedPage(0, 3, "界"));
        case "3":
          return HttpResponse.json(archivedPage(3, 9, " tail\n"));
        case "9":
          return HttpResponse.json(archivedPage(9, 9, ""));
        default:
          return new HttpResponse(null, { status: 416 });
      }
    }),
    http.get(`${target}/log`, ({ request }) => {
      currentRequests.push(request.url);
      return new HttpResponse(null, { status: 500 });
    }),
    http.get(`${target}/log/events`, ({ request }) => {
      currentRequests.push(request.url);
      return new HttpResponse(null, { status: 500 });
    }),
  );
  openArchive();
  const log = await screen.findByRole("log", { name: "Build output" });
  expect(await within(log).findByText("界 tail")).toBeVisible();
  await waitFor(() =>
    expect(screen.queryByText(/Loading .*archived/)).not.toBeInTheDocument(),
  );
  expect(offsets).toEqual(["0", "3", "9"]);
  const currentLink = screen.getByRole("link", {
    name: "Open current build log",
  });
  expect(decodeURIComponent(currentLink.getAttribute("href")!)).toBe(
    decodeURIComponent(route),
  );
  expect(screen.queryByRole("link", { name: /raw log|download/i })).toBeNull();
  expect(
    screen.queryByRole("button", { name: /(?:next|previous) page/i }),
  ).not.toBeInTheDocument();
  expect(screen.queryByText("End of archived log.")).not.toBeInTheDocument();
  expect(currentRequests).toEqual([]);
});

test("shows an empty archive when the first page is EOF", async () => {
  server.use(
    http.get(archive, () => HttpResponse.json(archivedPage(0, 0, ""))),
  );
  openArchive();
  expect(await screen.findByText("This archived log is empty.")).toBeVisible();
  expect(screen.queryByRole("log")).not.toBeInTheDocument();
});

test.each([
  [403, "You don’t have permission to view this archived log."],
  [
    404,
    "This attempt or its archived log wasn’t found. The log may have expired.",
  ],
  [410, "This archived log has expired."],
  [503, "Couldn’t load the archived log."],
])("reports HTTP %s and retries the same attempt", async (status, message) => {
  const offsets: (string | null)[] = [];
  server.use(
    http.get(archive, ({ request }) => {
      offsets.push(new URL(request.url).searchParams.get("offset"));
      if (offsets.length === 1) return new HttpResponse(null, { status });
      return HttpResponse.json(
        offsets.at(-1) === "0"
          ? archivedPage(0, 5, "test\n")
          : archivedPage(5, 5, ""),
      );
    }),
  );
  const { user } = openArchive();
  await screen.findByText(message);
  expect(screen.queryByRole("log")).not.toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByRole("log", { name: "Build output" });
  await waitFor(() => expect(offsets).toEqual(["0", "0", "5"]));
});

test("keeps the viewer and retries a rejected continuation at its original offset", async () => {
  const offsets: string[] = [];
  server.use(
    http.get(archive, ({ request }) => {
      const offset = new URL(request.url).searchParams.get("offset")!;
      offsets.push(offset);
      const page =
        offset === "0"
          ? archivedPage(0, 6, "first\n")
          : offsets.length === 2
            ? archivedPage(0, 6, "stale\n")
            : offset === "6"
              ? archivedPage(6, 13, "second\n")
              : archivedPage(13, 13, "");
      return HttpResponse.json(page);
    }),
  );
  const { user } = openArchive();
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Couldn’t load the archived log.",
  );
  const log = screen.getByRole("log");
  expect(within(log).getByText("first")).toBeVisible();
  expect(within(log).queryByText("stale")).not.toBeInTheDocument();
  const highlight = screen.getByRole("checkbox", { name: "Highlight log" });
  await user.click(highlight);
  await user.click(screen.getByRole("button", { name: "Retry" }));
  expect(await within(log).findByText("second")).toBeVisible();
  expect(within(log).getByText("first")).toBeVisible();
  expect(highlight).not.toBeChecked();
  await waitFor(() => expect(offsets).toEqual(["0", "6", "6", "13"]));
});

test("aborts an obsolete continuation when switching archived jobs", async () => {
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  let continuation: AbortSignal | undefined;
  server.use(
    http.get(
      `${target}/jobs/:job/attempts/0/log`,
      async ({ params, request }) => {
        const offset = new URL(request.url).searchParams.get("offset");
        if (params.job === "43") {
          return HttpResponse.json(
            offset === "0"
              ? archivedPage(0, 8, "new job\n")
              : archivedPage(8, 8, ""),
          );
        }
        if (offset === "0")
          return HttpResponse.json(archivedPage(0, 8, "old job\n"));
        continuation = request.signal;
        await held;
        return HttpResponse.json(archivedPage(8, 20, "late output\n"));
      },
    ),
  );
  const { router } = openArchive();
  try {
    await screen.findByText("old job");
    await waitFor(() => expect(continuation).toBeDefined());
    await act(() =>
      router.navigate({
        to: "/package/live_build_log/$project/$package/$repository/$arch",
        params: {
          project: "Factory",
          package: "hello:debug",
          repository: "standard",
          arch: "x86_64",
        },
        search: { jobId: 43, attempt: 0 },
      }),
    );
    expect(await screen.findByText("new job")).toBeVisible();
    expect(screen.queryByText("old job")).not.toBeInTheDocument();
    expect(continuation?.aborted).toBe(true);
  } finally {
    release();
  }
});
