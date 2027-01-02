import { useMutation } from "@tanstack/react-query";
import { useDeferredValue, useId, useMemo, useRef } from "react";
import type { Schema } from "../api/client";
import { downloadBlob } from "../api/download";
import { ProblemError } from "../api/problem";
import { invalidatePermissions, problemMessage } from "../api/problemMessage";
import { Pagination } from "../components/Pagination";
import { Button } from "../components/ui/button";
import { Card, CardContent } from "../components/ui/card";
import { Input } from "../components/ui/input";
import {
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "../components/ui/table";
import { useClientPagination } from "../pagination/usePagination";
import { formatBytes } from "../resources/format";

type Binary = Schema["BuildBinary"];
type DownloadBinary = (filename: string) => Promise<Blob>;

const bytes = new Intl.NumberFormat();
const modified = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium",
  timeStyle: "short",
});

function downloadMessage(error: Error) {
  if (error instanceof ProblemError) {
    if (error.status === 403)
      return "You do not have permission to download this file.";
    if (error.status === 404)
      return "This file is no longer available. Reload the page to check the current list.";
  }
  return problemMessage(error);
}

function BinaryRow({
  download,
  binary: { filename, size, mtime },
}: {
  download: DownloadBinary;
  binary: Binary;
}) {
  const statusId = useId();
  const date = new Date(mtime * 1000);
  const mutation = useMutation({
    async mutationFn() {
      const blob = await download(filename);
      downloadBlob(blob, filename);
    },
    onError: (error) => invalidatePermissions(error),
  });

  return (
    <TableRow className="tw:[&>*]:align-top">
      <TableHead
        scope="row"
        className="tw:h-auto tw:min-w-40 tw:px-4 tw:py-3 tw:font-mono tw:wrap-anywhere tw:whitespace-normal"
      >
        {filename}
      </TableHead>
      <TableCell className="tw:px-4 tw:py-3 tw:text-right tw:tabular-nums">
        <data value={size} title={`${bytes.format(size)} bytes`}>
          {formatBytes(size)}
        </data>
      </TableCell>
      <TableCell className="tw:px-4 tw:py-3 tw:text-muted-foreground">
        <time dateTime={date.toISOString()}>{modified.format(date)}</time>
      </TableCell>
      <TableCell className="tw:px-4 tw:whitespace-normal">
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="tw:aria-disabled:opacity-60"
          aria-label={`Download ${filename}`}
          aria-disabled={mutation.isPending || undefined}
          aria-describedby={mutation.isError ? statusId : undefined}
          onClick={() => {
            if (!mutation.isPending) mutation.mutate();
          }}
        >
          Download
        </Button>
        <div role="status" id={statusId}>
          {mutation.isPending && (
            <p className="tw:mt-2 tw:mb-0 tw:text-xs tw:whitespace-nowrap tw:text-muted-foreground">
              Downloading<span className="tw:sr-only"> {filename}</span>…
            </p>
          )}
          {mutation.isError && (
            <p className="tw:mt-2 tw:mb-0 tw:w-48 tw:text-sm tw:wrap-anywhere tw:text-status-failed-foreground">
              <span className="tw:sr-only">{filename}: </span>
              Could not download. {downloadMessage(mutation.error)}
            </p>
          )}
        </div>
      </TableCell>
    </TableRow>
  );
}

function BinaryList({
  binaries,
  caption,
  download,
}: {
  binaries: readonly Binary[];
  caption: string;
  download: DownloadBinary;
}) {
  const captionId = useId();
  return (
    <div
      className="tw:overflow-x-auto tw:rounded-lg tw:border tw:border-border tw:bg-card tw:text-card-foreground tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-focus"
      tabIndex={0}
      role="region"
      aria-labelledby={captionId}
    >
      <table className="tw:w-full tw:border-collapse tw:text-sm">
        <TableCaption id={captionId} className="tw:sr-only">
          {caption}
        </TableCaption>
        <TableHeader className="tw:bg-muted tw:[&_th]:px-4">
          <TableRow className="tw:hover:bg-muted">
            <TableHead scope="col">File</TableHead>
            <TableHead scope="col" className="tw:text-right">
              Size
            </TableHead>
            <TableHead scope="col">Modified</TableHead>
            <TableHead scope="col">Download</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {binaries.map((binary) => (
            <BinaryRow
              key={binary.filename}
              binary={binary}
              download={download}
            />
          ))}
        </TableBody>
      </table>
    </div>
  );
}

export function filterBinaries(binaries: readonly Binary[], query: string) {
  if (!query) return binaries;
  const needle = query.toLowerCase();
  return binaries.filter(({ filename }) =>
    filename.toLowerCase().includes(needle),
  );
}

export function BinaryBrowser({
  binaries,
  download,
  caption,
  emptyMessage,
  scope,
  query,
  onQueryChange,
}: {
  binaries: readonly Binary[];
  download: DownloadBinary;
  caption: string;
  emptyMessage: string;
  scope: string;
  query: string;
  onQueryChange: (query: string) => void;
}) {
  const filterId = useId();
  const filterInput = useRef<HTMLInputElement>(null);
  const deferredQuery = useDeferredValue(query);
  const matches = useMemo(
    () => filterBinaries(binaries, deferredQuery),
    [binaries, deferredQuery],
  );
  const { items, pagination } = useClientPagination(
    matches,
    JSON.stringify([scope, deferredQuery]),
  );

  return (
    <>
      {binaries.length > 0 && (
        <div className="tw:grid tw:max-w-sm tw:gap-1.5">
          <label htmlFor={filterId} className="tw:text-sm tw:font-medium">
            Filter files
          </label>
          <Input
            ref={filterInput}
            id={filterId}
            name="q"
            type="search"
            autoComplete="off"
            spellCheck={false}
            value={query}
            onChange={(event) => onQueryChange(event.currentTarget.value)}
          />
        </div>
      )}
      {items.length > 0 ? (
        <>
          <BinaryList
            key={scope}
            binaries={items}
            caption={caption}
            download={download}
          />
          <Pagination {...pagination} label="Binaries" />
        </>
      ) : (
        <Card size="sm">
          <CardContent>
            <p className="tw:mb-0 tw:text-muted-foreground">
              {binaries.length ? "No files match your filter." : emptyMessage}
            </p>
            {binaries.length > 0 && (
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="tw:mt-3"
                onClick={() => {
                  filterInput.current?.focus();
                  onQueryChange("");
                }}
              >
                Clear filter
              </Button>
            )}
          </CardContent>
        </Card>
      )}
    </>
  );
}
