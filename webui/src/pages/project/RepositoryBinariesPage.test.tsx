import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { act, render, screen } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { expect, test } from "vitest";
import { queryClient } from "../../api/client";
import { repositoryBinariesOptions } from "../../api/queries/binaries";
import { createAppRouter } from "../../router";
import { server } from "../../test/server";

const route = "/repositories/Factory/standard";
const api = "/ui-api/v1/projects/Factory/repositories/standard";
const target = { project: "Factory", repository: "standard", arch: "x86_64" };

function openBinaries(arch: string) {
  const history = createMemoryHistory({
    initialEntries: [`${route}/${arch}/binaries`],
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={createAppRouter(history)} />
    </QueryClientProvider>,
  );
  return history;
}

test("switching architectures never displays a late response for the old target", async () => {
  let signalRequested!: () => void;
  const requested = new Promise<void>((resolve) => {
    signalRequested = resolve;
  });
  let release!: () => void;
  const blocked = new Promise<void>((resolve) => {
    release = resolve;
  });
  const x86 = { filename: "hello.x86_64.rpm", size: 48, mtime: 0 };
  const arm = { filename: "hello.aarch64.rpm", size: 60, mtime: 0 };
  server.use(
    http.get(`${api}/x86_64/binaries`, async () => {
      signalRequested();
      await blocked;
      return HttpResponse.json([x86]);
    }),
    http.get(`${api}/aarch64/binaries`, () => HttpResponse.json([arm])),
  );

  const history = openBinaries("x86_64");
  try {
    await requested;
    const lateResponse = queryClient.fetchQuery(
      repositoryBinariesOptions(target),
    );
    await act(async () => history.push(`${route}/aarch64/binaries`));
    expect(
      await screen.findByRole("rowheader", { name: arm.filename }),
    ).toBeVisible();
    await act(async () => {
      release();
      await lateResponse;
    });
    expect(screen.getByText("aarch64", { exact: true })).toBeVisible();
    expect(screen.getByRole("rowheader", { name: arm.filename })).toBeVisible();
    expect(
      screen.queryByRole("rowheader", { name: x86.filename }),
    ).not.toBeInTheDocument();
  } finally {
    release();
  }
});

test("shows an empty repository without an artifacts table", async () => {
  server.use(http.get(`${api}/x86_64/binaries`, () => HttpResponse.json([])));
  openBinaries("x86_64");
  expect(
    await screen.findByText("No binaries are available for this repository."),
  ).toBeVisible();
  expect(screen.queryByRole("table")).not.toBeInTheDocument();
});

test("shows the not-found page for a target that is not configured", async () => {
  server.use(
    http.get(`${api}/unknown/binaries`, () =>
      HttpResponse.json({ title: "Not Found", status: 404 }, { status: 404 }),
    ),
  );
  openBinaries("unknown");
  expect(
    await screen.findByRole("heading", { name: "Page Not Found" }),
  ).toBeVisible();
});
