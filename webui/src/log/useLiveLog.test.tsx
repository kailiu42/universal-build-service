import { QueryClient } from "@tanstack/react-query";
import { renderHook, waitFor } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { expect, it } from "vitest";
import type { Schema } from "../api/client";
import { logOptions, logUrl } from "../api/queries/logs";
import { server } from "../test/server";
import { logLine } from "./logBuffer";
import { useLiveLog } from "./useLiveLog";

it("keeps the beginning of the current archive and reads it through EOF by byte cursor", async () => {
  const target = {
    project: "Factory",
    package: "hello",
    repository: "standard",
    arch: "x86_64",
  };
  const page: Schema["BuildLog"] = {
    state: "archived",
    attempt: null,
    start_offset: 0,
    end_offset: 2,
    // One invalid byte, decoded as U+FFFD, followed by a newline.
    text: "�\n",
    truncated_before: false,
    job: { code: "succeeded", details: null, worker: null, started_at: null },
  };
  server.use(
    http.get(logUrl(target), ({ request }) => {
      switch (new URL(request.url).searchParams.get("offset")) {
        case "0":
          return HttpResponse.json(page);
        case "2":
          return HttpResponse.json({
            ...page,
            start_offset: 2,
            end_offset: 7,
            text: "done\n",
            truncated_before: true,
          });
        case "7":
          return HttpResponse.json({
            ...page,
            start_offset: 7,
            end_offset: 7,
            text: "",
            truncated_before: true,
          });
        default:
          return new HttpResponse(null, { status: 400 });
      }
    }),
  );
  const client = new QueryClient();
  const snapshot = await client.fetchQuery(logOptions(target));
  client.clear();
  const { result } = renderHook(() => useLiveLog(target, snapshot));

  expect(logLine(result.current.buffer, 0)).toBe("�");
  await waitFor(() => expect(result.current.mode).toBe("archived"));
  const { buffer } = result.current;
  expect(buffer.count).toBe(2);
  expect([logLine(buffer, 0), logLine(buffer, 1)]).toEqual(["�", "done"]);
});
