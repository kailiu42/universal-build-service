import { expect, test } from "vitest";
import {
  formatBytes,
  formatCores,
  formatDuration,
  formatNumber,
  formatPercent,
  noData,
} from "./format";

test.each([
  [formatNumber, "0"],
  [formatBytes, "0 B"],
  [formatCores, "0 cores"],
  [formatDuration, "0 ms"],
  [formatPercent, "0%"],
] as const)(
  "distinguishes missing observations from measured zero (%#)",
  (format, zero) => {
    expect(format(null)).toBe(noData);
    expect(format(undefined)).toBe(noData);
    expect(format(0)).toBe(zero);
  },
);

test("uses binary byte units and does not round a memory lower bound upward", () => {
  const gibibyte = 1024 ** 3;
  expect(formatBytes(1.5 * gibibyte)).toBe("1.5 GiB");
  const bytes = Math.ceil(1.126 * gibibyte);
  expect(formatBytes(bytes)).toBe("1.13 GiB");
  expect(formatBytes(bytes, true)).toBe("at least 1.12 GiB");
  expect(formatBytes(null, true)).toBe(noData);
});

test("converts the wire units without hiding sub-core values or utilization over 100%", () => {
  expect(formatCores(1)).toBe("0.001 cores");
  expect(formatCores(1000)).toBe("1 core");
  expect(formatDuration(90_000)).toBe("1.5 min");
  expect(formatPercent(1.0123)).toBe("101.23%");
  expect(formatPercent(0.9896)).toBe("98.96%");
});

