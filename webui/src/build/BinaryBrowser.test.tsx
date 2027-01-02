import { QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { expect, test } from "vitest";
import { queryClient, type Schema } from "../api/client";
import { BinaryBrowser, filterBinaries } from "./BinaryBrowser";

const caption = "Build artifacts";
const emptyMessage = "No binaries are available for this build target.";
const binary = (filename: string, size = 2048) => ({
  filename,
  size,
  mtime: 0,
});

function Browser({
  binaries,
  scope = "first target",
}: {
  binaries: readonly Schema["BuildBinary"][];
  scope?: string;
}) {
  const [query, setQuery] = useState("");
  return (
    <QueryClientProvider client={queryClient}>
      <BinaryBrowser
        binaries={binaries}
        download={async () => new Blob()}
        caption={caption}
        emptyMessage={emptyMessage}
        scope={scope}
        query={query}
        onQueryChange={setQuery}
      />
    </QueryClientProvider>
  );
}

test("filters filenames by a case-insensitive literal substring", () => {
  const match = binary("libC++.RPM");
  const binaries = [match, binary("libcXrpm"), binary("libc++-rpm")];
  expect(filterBinaries(binaries, "c++.rpm")).toEqual([match]);
  expect(filterBinaries(binaries, ".")).toEqual([match]);
  expect(filterBinaries(binaries, "")).toEqual(binaries);
});

test("resets pagination for a new filter and for a new target", async () => {
  const binaries = [
    binary("README"),
    ...Array.from({ length: 201 }, (_, index) => binary(`file-${index}.rpm`)),
  ];
  const { rerender } = render(<Browser binaries={binaries} />);
  const next = () =>
    fireEvent.click(screen.getByRole("button", { name: "Next" }));
  next();
  expect(screen.queryByRole("rowheader", { name: "README" })).toBeNull();

  fireEvent.change(screen.getByRole("searchbox", { name: "Filter files" }), {
    target: { value: ".rpm" },
  });
  expect(
    await screen.findByRole("rowheader", { name: "file-0.rpm" }),
  ).toBeVisible();

  next();
  expect(screen.queryByRole("rowheader", { name: "file-0.rpm" })).toBeNull();
  rerender(<Browser binaries={binaries} scope="second target" />);
  expect(screen.getByRole("rowheader", { name: "file-0.rpm" })).toBeVisible();
});

test("distinguishes a filter with no matches from an empty target", async () => {
  const { rerender } = render(<Browser binaries={[binary("hello.rpm")]} />);
  const filter = screen.getByRole("searchbox", { name: "Filter files" });
  fireEvent.change(filter, { target: { value: "missing" } });
  expect(await screen.findByText("No files match your filter.")).toBeVisible();
  expect(screen.queryByRole("table", { name: caption })).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Clear filter" }));
  expect(filter).toHaveValue("");
  expect(filter).toHaveFocus();
  expect(
    await screen.findByRole("rowheader", { name: "hello.rpm" }),
  ).toBeVisible();

  rerender(<Browser binaries={[]} />);
  expect(screen.getByText(emptyMessage)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Clear filter" })).toBeNull();
});

test("shows readable sizes without losing the exact byte count", () => {
  render(<Browser binaries={[binary("hello.rpm", 2049)]} />);
  expect(screen.getByRole("table", { name: caption })).toBeVisible();
  const exact = `${new Intl.NumberFormat().format(2049)} bytes`;
  const size = screen.getByTitle(exact);
  expect(size).toHaveTextContent("2 KiB");
  expect(size).toHaveAttribute("value", "2049");
});
