import { QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { queryClient, sessionOptions, type Schema } from "../api/client";
import { packageOptions } from "../api/queries/packages";
import { createAppRouter } from "../router";
import { anonymous, authenticated } from "../test/fixtures";
import { liveLog, phasedLog } from "../test/fixtures/logs";
import { pkg } from "../test/fixtures/p1";
import { server } from "../test/server";
import { appendChunk, appendSnapshot, restartLog } from "./logBuffer";
import { LogViewer } from "./LogViewer";
import type { LiveLog } from "./useLiveLog";

const target = {
  project: "Factory",
  package: "example",
  repository: "standard",
  arch: "x86_64",
};
const rowHeight = 22;
const initialViewportHeight = 5 * rowHeight;
const errorRow = 8;
const text =
  Array.from({ length: 39 }, (_, row) =>
    row === errorRow ? "error: build failed\n" : `Compiling file ${row}\n`,
  ).join("") + "Partial line";
const snapshot = {
  ...liveLog,
  start_offset: 0,
  end_offset: text.length,
  text,
  truncated_before: false,
};

let hidden: boolean;
let viewportHeight: number;
const elementPrototype = Element.prototype;
const originalScrollTo = Object.getOwnPropertyDescriptor(
  elementPrototype,
  "scrollTo",
);

beforeEach(() => {
  hidden = false;
  viewportHeight = initialViewportHeight;
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  vi.useFakeTimers({
    toFake: ["requestAnimationFrame", "cancelAnimationFrame"],
  });

  // Give the real virtualizer layout in jsdom. The spacer's rendered height
  // governs clamping; scroll events are delivered separately from writes.
  const geometry = {
    clientWidth: () => 640,
    clientHeight: () => viewportHeight,
    scrollHeight: (element: Element) =>
      Number.parseFloat(
        element.querySelector<HTMLElement>(".log-lines")?.style.height ?? "",
      ) || 0,
  };
  for (const key of ["clientWidth", "clientHeight", "scrollHeight"] as const) {
    const original = Object.getOwnPropertyDescriptor(
      elementPrototype,
      key,
    )!.get!;
    vi.spyOn(elementPrototype, key, "get").mockImplementation(function (
      this: Element,
    ) {
      return this.classList.contains("log-viewport")
        ? geometry[key](this)
        : original.call(this);
    });
  }
  Object.defineProperty(elementPrototype, "scrollTo", {
    configurable: true,
    value(this: Element, { top }: ScrollToOptions) {
      this.scrollTop = Math.max(
        0,
        Math.min(top ?? this.scrollTop, this.scrollHeight - this.clientHeight),
      );
    },
  });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  if (originalScrollTo) {
    Object.defineProperty(elementPrototype, "scrollTo", originalScrollTo);
  } else {
    Reflect.deleteProperty(elementPrototype, "scrollTo");
  }
});

function frame() {
  act(() => {
    vi.advanceTimersToNextFrame();
  });
}

function visibilityChange(isHidden: boolean) {
  hidden = isHidden;
  fireEvent(document, new Event("visibilitychange"));
}

function followButton(name: "Pause" | "Follow") {
  return screen.getByRole("button", { name });
}

function timingLog(job: LiveLog["job"], mode: LiveLog["mode"]) {
  return (
    <LogViewer
      target={target}
      log={{ buffer: restartLog(snapshot.attempt), job, mode }}
    />
  );
}

test("updates the elapsed time from the server start without log batches", () => {
  vi.useRealTimers();
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.setSystemTime((snapshot.job.started_at + 138) * 1000);
  const { rerender } = render(timingLog(snapshot.job, "live"));
  const timer = screen.getByRole("timer");
  const status = screen.getByRole("status");
  expect(status).toHaveTextContent("Building");
  expect(status).not.toContainElement(timer);
  expect(timer).toHaveAttribute("aria-live", "off");
  expect(timer).toHaveTextContent("Elapsed 2m 18s");

  act(() => vi.advanceTimersByTime(1000));
  expect(timer).toHaveTextContent("Elapsed 2m 19s");

  // A delayed tick or reconnect should not count from the last rendered value.
  vi.setSystemTime((snapshot.job.started_at + 200) * 1000);
  rerender(timingLog(snapshot.job, "polling"));
  act(() => vi.advanceTimersByTime(1000));
  expect(timer).toHaveTextContent("Elapsed 3m 21s");

  rerender(
    timingLog(
      {
        ...snapshot.job,
        code: "succeeded",
        finished_at: snapshot.job.started_at + 247,
      },
      "archived",
    ),
  );
  expect(screen.queryByRole("timer")).not.toBeInTheDocument();
  expect(status).toHaveTextContent("Build succeeded");
  act(() => vi.advanceTimersByTime(5000));
  expect(screen.getByText("4m 07s")).toBeVisible();
});

test.each([
  [0, "0s"],
  [42, "42s"],
  [60, "1m 00s"],
  [247, "4m 07s"],
  [3600, "1h 00m 00s"],
  [3912, "1h 05m 12s"],
])("formats a completed build of %i seconds as %s", (seconds, elapsed) => {
  render(
    timingLog(
      {
        ...snapshot.job,
        code: "failed",
        finished_at: snapshot.job.started_at + seconds,
      },
      "archived",
    ),
  );
  expect(screen.getByRole("status")).toHaveTextContent("Build failed");
  expect(screen.getByText(elapsed)).toBeVisible();
});

test("does not invent elapsed time without the required timestamps", () => {
  const { rerender } = render(
    timingLog({ ...snapshot.job, started_at: null }, "live"),
  );
  expect(screen.queryByRole("timer")).not.toBeInTheDocument();
  expect(screen.queryByText(/Elapsed/)).not.toBeInTheDocument();

  // Older archives can report a stale building code and no finish time.
  rerender(timingLog(snapshot.job, "archived"));
  expect(screen.getByRole("status")).toHaveTextContent("Build finished");
  expect(screen.queryByRole("timer")).not.toBeInTheDocument();
  expect(screen.queryByText(/Elapsed/)).not.toBeInTheDocument();

  rerender(
    timingLog(
      { ...snapshot.job, code: "failed", finished_at: null },
      "archived",
    ),
  );
  expect(screen.getByRole("status")).toHaveTextContent("Build failed");
  expect(screen.queryByText(/Elapsed/)).not.toBeInTheDocument();
});

function mountLog() {
  let buffer = appendSnapshot(restartLog(snapshot.attempt), snapshot);
  const viewer = () => (
    <LogViewer
      target={target}
      log={{ buffer, job: snapshot.job, mode: "live" }}
    />
  );
  const { rerender } = render(viewer());
  const viewport = screen.getByRole("log", { name: "Build output" });
  const scroll = () => fireEvent.scroll(viewport);
  const end = () => viewport.scrollHeight - viewport.clientHeight;

  expect(viewport.scrollTop).toBe(40 * rowHeight - initialViewportHeight);
  scroll();
  frame();
  frame();

  return {
    viewport,
    end,
    append(text: string) {
      const offset = buffer.offset;
      buffer = appendChunk(
        buffer,
        { attempt: snapshot.attempt, offset, text },
        offset + text.length,
      );
      rerender(viewer());
    },
    moveTo(top: number) {
      viewport.scrollTop = top;
      scroll();
    },
    scroll,
  };
}

function mountPhasedLog(text = phasedLog.text) {
  const buffer = appendSnapshot(restartLog(phasedLog.attempt), {
    ...phasedLog,
    text,
    end_offset: new TextEncoder().encode(text).length,
  });
  render(
    <LogViewer
      target={target}
      log={{ buffer, job: phasedLog.job, mode: "live" }}
    />,
  );
  const viewport = screen.getByRole("log", { name: "Build output" });
  fireEvent.scroll(viewport);
  return viewport;
}

function phaseDisclosure(name: string) {
  return screen.getByRole("button", { name: new RegExp(`\\b${name}\\b`) });
}

test("groups completed and running phases without hiding ungrouped output", () => {
  viewportHeight = 40 * rowHeight;
  const running = phasedLog.text.slice(
    0,
    phasedLog.text.indexOf("[ubs-phase] event=end phase=artifacts_collect"),
  );
  const viewport = mountPhasedLog(running);
  const provider = phaseDisclosure("provider_prepare");
  const build = phaseDisclosure("package_build");
  const artifacts = phaseDisclosure("artifacts_collect");
  expect(provider).toHaveAttribute("aria-expanded", "false");
  expect(provider).toHaveAttribute("data-status", "ok");
  expect(build).toHaveAttribute("aria-expanded", "true");
  expect(build).toHaveAttribute("data-status", "failed");
  expect(artifacts).toHaveAttribute("aria-expanded", "true");
  expect(artifacts).toHaveAttribute("data-status", "running");
  expect(viewport.querySelector("[data-phase-failed]")).toHaveTextContent(
    "error: RPM build failed",
  );
  expect(viewport).toHaveTextContent("Collecting build results");

  fireEvent.click(provider);
  expect(provider).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("Waiting for the builder")).toBeVisible();
  fireEvent.click(provider);
  expect(screen.queryByText("Waiting for the builder")).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Expand all" }));
  expect(screen.getByText("Fetching hello.spec")).toBeVisible();
  expect(screen.getByText("Installing build dependencies")).toBeVisible();
  expect(viewport).not.toHaveTextContent("========");
  fireEvent.click(screen.getByRole("button", { name: "Collapse all" }));
  expect(build).toHaveAttribute("aria-expanded", "false");
  expect(artifacts).toHaveAttribute("aria-expanded", "false");
  expect(viewport).toHaveTextContent("Starting build");
  expect(viewport).toHaveTextContent("Worker selected");
  expect(viewport).not.toHaveTextContent("error: RPM build failed");
  expect(viewport).not.toHaveTextContent("Collecting build results");

  const download =
    "/ui-api/v1/projects/Factory/packages/example/repositories/standard/x86_64/log/download?which=current";
  for (const name of ["Raw log", "Download full log"]) {
    expect(screen.getByRole("link", { name })).toHaveAttribute(
      "href",
      download,
    );
  }
});

test("jumping to a phase opens it and scrolls away from the followed tail", async () => {
  const viewport = mountPhasedLog(
    phasedLog.text + "Output after the build\n".repeat(40),
  );
  const followedTop = viewport.scrollTop;
  expect(followedTop).toBeGreaterThan(0);
  expect(followButton("Pause")).toBeVisible();
  const user = userEvent.setup();
  await user.click(screen.getByRole("combobox", { name: "Jump to phase" }));
  frame();
  await user.click(
    await screen.findByRole("option", {
      name: "2. provider_prepare (ubs-worker) — ok",
    }),
  );
  frame();
  fireEvent.scroll(viewport);
  expect(followButton("Follow")).toBeVisible();
  expect(viewport.scrollTop).toBeLessThan(followedTop);
  expect(phaseDisclosure("provider_prepare")).toHaveAttribute(
    "aria-expanded",
    "true",
  );
  expect(screen.getByText("Waiting for the builder")).toBeVisible();
});

test("jumping to an error opens its collapsed phase before scrolling", () => {
  const viewport = mountPhasedLog(
    phasedLog.text + "Output after the build\n".repeat(40),
  );
  const followedTop = viewport.scrollTop;
  fireEvent.click(screen.getByRole("button", { name: "Collapse all" }));
  expect(viewport).not.toHaveTextContent("error: RPM build failed");
  fireEvent.click(screen.getByRole("button", { name: "Previous error" }));
  frame();
  fireEvent.scroll(viewport);
  expect(followButton("Follow")).toBeVisible();
  expect(viewport.scrollTop).toBeLessThan(followedTop);
  expect(phaseDisclosure("package_build")).toHaveAttribute(
    "aria-expanded",
    "true",
  );
  expect(viewport.querySelector("[data-error-selected]")).toHaveTextContent(
    "error: RPM build failed",
  );
});

const flavoredPackage = "hello:debug";
const packagesApi = "/ui-api/v1/projects/Factory/packages";
const flavoredApi = `${packagesApi}/${encodeURIComponent(flavoredPackage)}`;
const logApi = `${flavoredApi}/repositories/standard/x86_64/log`;

function openFlavoredLog() {
  vi.useRealTimers();
  const router = createAppRouter(
    createMemoryHistory({
      initialEntries: [
        `/package/live_build_log/Factory/${encodeURIComponent(flavoredPackage)}/standard/x86_64`,
      ],
    }),
  );
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

test.each([false, true])(
  "hides controls without source permission (signed in: %s)",
  async (signedIn) => {
    queryClient.setQueryData(
      sessionOptions.queryKey,
      signedIn ? authenticated : anonymous,
    );
    const requestedPackages: string[] = [];
    server.use(
      http.get(logApi, () =>
        HttpResponse.json({ ...snapshot, state: "archived" }),
      ),
      http.get(`${packagesApi}/:name`, ({ params }) => {
        requestedPackages.push(String(params.name));
        // A flavored grant must not override a source-package denial.
        return HttpResponse.json({
          ...pkg,
          permissions: { ...pkg.permissions, rebuild: params.name !== "hello" },
        });
      }),
    );
    openFlavoredLog();
    await screen.findByText("Build finished");
    if (signedIn) {
      await waitFor(() =>
        expect(
          queryClient.getQueryData(packageOptions("Factory", "hello").queryKey),
        ).toMatchObject({ permissions: { rebuild: false } }),
      );
    }
    expect(requestedPackages).toEqual(signedIn ? ["hello"] : []);
    expect(
      screen.queryByRole("button", { name: "Wipe binaries" }),
    ).not.toBeInTheDocument();
  },
);

test("tracks live job status and retains accepted feedback across the archived snapshot", async () => {
  queryClient.setQueryData(sessionOptions.queryKey, authenticated);
  let current: Schema["BuildLog"] = snapshot;
  let events: ReadableStreamDefaultController<Uint8Array> | undefined;
  const requests: unknown[] = [];
  server.use(
    http.get(logApi, () => HttpResponse.json(current)),
    http.get(
      `${logApi}/events`,
      () =>
        new HttpResponse(
          new ReadableStream<Uint8Array>({
            start(controller) {
              events = controller;
            },
          }),
          { headers: { "Content-Type": "text/event-stream" } },
        ),
    ),
    http.post(`${flavoredApi}/restartbuild`, async ({ request }) => {
      requests.push(await request.json());
      // An archived log can keep the last job code ("building").
      current = { ...snapshot, state: "archived" };
      return new HttpResponse(null, { status: 202 });
    }),
  );
  openFlavoredLog();
  const user = userEvent.setup();
  const restart = await screen.findByRole("button", { name: "Restart build" });
  await waitFor(() => expect(events).toBeDefined());
  function publishStatus(code: string) {
    events!.enqueue(
      new TextEncoder().encode(
        `event: status\ndata: ${JSON.stringify({ ...snapshot.job, code })}\n\n`,
      ),
    );
  }
  await user.click(restart);
  const dialog = await screen.findByRole("dialog", { name: "Restart build" });
  const confirm = within(dialog).getByRole("button", { name: "Restart build" });
  publishStatus("failed");
  await waitFor(() => expect(confirm).toBeDisabled());
  await user.click(confirm);
  expect(requests).toEqual([]);
  await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
  await waitFor(() => expect(dialog).not.toBeInTheDocument());

  publishStatus("building");
  await user.click(
    await screen.findByRole("button", { name: "Restart build" }),
  );
  const retry = await screen.findByRole("dialog", { name: "Restart build" });
  expect(retry).toHaveTextContent(
    "hello:debug in Factory for standard / x86_64",
  );
  await user.click(
    within(retry).getByRole("button", { name: "Restart build" }),
  );

  await screen.findByText("Build finished");
  expect(await screen.findByText(/request accepted/i)).toBeVisible();
  expect(requests).toEqual([{ repository: "standard", arch: "x86_64" }]);
  expect(
    screen.queryByRole("button", { name: "Abort build" }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Restart build" }),
  ).not.toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Wipe binaries" }),
  ).not.toBeInTheDocument();
});

test("recovers at visibility regain without a new log batch", () => {
  const { viewport, end, moveTo, append } = mountLog();
  visibilityChange(true);
  moveTo(220);
  append("\nOutput while hidden\n");

  expect(followButton("Pause")).toBeVisible();
  expect(viewport.scrollTop).toBe(220);
  visibilityChange(false);
  expect(viewport.scrollTop).toBe(220);
  frame();

  expect(viewport.scrollTop).toBe(end());
  expect(followButton("Pause")).toBeVisible();
});

test("recovers on window focus without a visibility change", () => {
  const { viewport, end } = mountLog();
  // The browser can retain a stale scroll position without delivering a scroll
  // or visibility event to the viewer.
  viewport.scrollTop = 220;
  fireEvent.focus(window);
  expect(viewport.scrollTop).toBe(220);
  frame();

  expect(viewport.scrollTop).toBe(end());
  expect(followButton("Pause")).toBeVisible();
});

test("follows consecutive reconnect batches before the recovery frame", () => {
  const { viewport, end, moveTo, append, scroll } = mountLog();
  visibilityChange(true);
  moveTo(220);
  visibilityChange(false);

  append("\nFirst reconnect batch\n");
  const firstEnd = end();
  expect(viewport.scrollTop).toBe(firstEnd);
  append("Second reconnect batch\n");
  expect(viewport.scrollTop).toBe(firstEnd + rowHeight);
  scroll();
  frame();

  expect(viewport.scrollTop).toBe(end());
  expect(followButton("Pause")).toBeVisible();
});

test("follows an offset-only append that extends the partial last row", () => {
  const { viewport, end, append } = mountLog();
  const previousEnd = end();
  viewport.scrollTop = 220;
  append(" continued");

  expect(end()).toBe(previousEnd);
  expect(viewport.scrollTop).toBe(previousEnd);
  expect(followButton("Pause")).toBeVisible();
});

test("does not pause on a backward read-back of a programmatic scroll", () => {
  const { viewport, end, scroll } = mountLog();
  const previousEnd = end();
  viewportHeight += 2 * rowHeight;
  fireEvent.focus(window);
  frame();
  expect(viewport.scrollTop).toBe(previousEnd - 2 * rowHeight);

  // Restore the geometry before the browser delivers the scroll event: the
  // write reads back at its target, but that target is no longer at the end.
  viewportHeight = initialViewportHeight;
  scroll();
  expect(viewport.scrollTop).toBeLessThan(end());
  expect(followButton("Pause")).toBeVisible();
});

test("visible user upscroll pauses even before a programmatic write reads back", () => {
  const { viewport, end, moveTo, append } = mountLog();
  append("\nMore output\n");
  expect(viewport.scrollTop).toBe(end());
  fireEvent.focus(window);
  moveTo(220);
  frame();

  expect(followButton("Follow")).toBeVisible();
  expect(viewport.scrollTop).toBe(220);
});

test.each([
  { button: "Pause", top: 220 },
  {
    button: "Previous error",
    top: (errorRow + 0.5) * rowHeight - initialViewportHeight / 2,
  },
])(
  "$button wins over queued recovery until Follow is clicked",
  ({ button, top }) => {
    const { viewport, end, append, scroll } = mountLog();
    viewport.scrollTop = 220;
    fireEvent.focus(window);
    fireEvent.click(screen.getByRole("button", { name: button }));

    expect(followButton("Follow")).toBeVisible();
    expect(viewport.scrollTop).toBe(top);
    scroll();
    frame();
    expect(viewport.scrollTop).toBe(top);

    append("\nMore output while paused\n");
    fireEvent.focus(window);
    frame();
    expect(viewport.scrollTop).toBe(top);
    expect(followButton("Follow")).toBeVisible();

    fireEvent.click(followButton("Follow"));
    expect(viewport.scrollTop).toBe(end());
    expect(followButton("Pause")).toBeVisible();
  },
);
