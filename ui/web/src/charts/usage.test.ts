// @vitest-environment jsdom
import type { UsageBucket } from "@gatekeeper/shared/api";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { api } from "../api/client";
import { useMyUsage } from "../api/me";
import { type Range, resolveRange } from "../api/usage";
import { rangeLabel } from "./RangePicker";
import { fillSeries, sumUsage, totalsByKey } from "./series";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const start = Date.UTC(2026, 11, 20);

const bucket = (ts: number, key: string | null, n: number): UsageBucket => ({
  ts,
  key,
  requests: n,
  tok_in: 10 * n,
  tok_cache_read: 20 * n,
  tok_cache_write: 30 * n,
  tok_out: 40 * n,
  cost_nusd: 1000 * n,
  queued_ms: 5 * n,
});

test("a series has every bucket of the range, adds up keys and marks the running one", () => {
  const slots = fillSeries({
    from: start,
    to: start + 4 * HOUR,
    bucket: "hour",
    at: start + 3 * HOUR + 1,
    buckets: [
      bucket(start + HOUR, "alice", 2),
      bucket(start + HOUR, "bob", 3),
      bucket(start + 3 * HOUR, "bob", 1),
    ],
  });
  expect(slots.map((s) => [s.ts, s.requests, s.cost_nusd, s.running])).toEqual([
    [start, 0, 0, false],
    [start + HOUR, 5, 5000, false],
    [start + 2 * HOUR, 0, 0, false],
    [start + 3 * HOUR, 1, 1000, true],
  ]);
});

test("day buckets cut in another time zone, across a clock change, keep their places", () => {
  // The server's midnights are one hour before UTC's, and two hours after the clock change.
  const days = [start - HOUR, start + DAY - 2 * HOUR];
  const slots = fillSeries({
    from: start,
    to: start + 3 * DAY,
    bucket: "day",
    at: 0,
    buckets: days.map((ts) => bucket(ts, null, 1)),
  });
  expect(slots.map((s) => s.requests)).toEqual([1, 1, 0]);
  expect(slots.slice(0, 2).map((s) => s.ts)).toEqual(days);
});

test.each([
  ["25 h day, before midnight", "2026-10-25T22:30Z", 26, ["2026-10-23T22:00Z"], [24, 25]],
  ["after the 23 h day", "2026-03-29T22:30Z", 31, ["2026-03-27T23:00Z"], [28, 29, 30]],
])("in Berlin exactly one day runs: %s", (_, now, end, sent, dates) => {
  vi.stubEnv("TZ", "Europe/Berlin");
  const at = Date.parse(now);
  const month = new Date(at).getMonth();
  const slots = fillSeries({
    from: new Date(2026, month, dates[0]).getTime(),
    to: new Date(2026, month, end).getTime(),
    bucket: "day",
    at,
    buckets: sent.map((ts) => bucket(Date.parse(ts), null, 1)),
  });
  expect(slots.map((s) => s.ts)).toEqual(dates.map((day) => new Date(2026, month, day).getTime()));
  expect(slots.map((s) => s.running)).toEqual(dates.map((day) => day === new Date(at).getDate()));
});

test("totals add every bucket, per key with the most tokens first", () => {
  const buckets = [
    bucket(start, "alice", 1),
    bucket(start, "bob", 5),
    bucket(start + HOUR, "alice", 2),
    bucket(start, null, 4),
  ];
  expect(sumUsage(buckets)).toEqual({
    requests: 12,
    tok_in: 120,
    tok_cache_read: 240,
    tok_cache_write: 360,
    tok_out: 480,
    cost_nusd: 12000,
    queued_ms: 60,
  });
  expect(totalsByKey(buckets).map((row) => [row.key, row.requests, row.cost_nusd])).toEqual([
    ["bob", 5, 5000],
    [null, 4, 4000],
    ["alice", 3, 3000],
  ]);
});

const local = (day: number, hour = 0) => new Date(2026, 11, day, hour).getTime();

test.each<[Range, number, number, "hour" | "day", string]>([
  ["7d", local(22), local(29), "day", "last 7 days"],
  ["30d", local(-1), local(29), "day", "last 30 days"],
  [{ from: "2026-12-03", to: "2026-12-04" }, local(3), local(5), "hour", "Dec 3, 2026 to Dec 4, 2026"],
  [{ from: "2026-12-03", to: "2026-12-05" }, local(3), local(6), "day", "Dec 3, 2026 to Dec 5, 2026"],
])("%j covers whole local days", (range, from, to, bucket, label) => {
  expect(resolveRange(range, local(28, 15))).toEqual({ from, to, bucket });
  expect(rangeLabel(range)).toBe(label);
});

test("a refetch after the clock moved asks for the new range", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(start + HOUR / 2);
  const get = vi.spyOn(api, "get").mockResolvedValue([]);
  const client = new QueryClient();
  const { result } = renderHook(() => useMyUsage("24h"), {
    wrapper: ({ children }: { children: ReactNode }) =>
      createElement(QueryClientProvider, { client }, children),
  });
  await waitFor(() => expect(result.current.data).toBeDefined());
  vi.setSystemTime(start + DAY + HOUR / 2);
  await act(() => result.current.refetch());
  expect(get.mock.calls.map(([path]) => path)).toEqual([
    `me/usage?from=${start - 23 * HOUR}&to=${start + HOUR}&bucket=hour`,
    `me/usage?from=${start + HOUR}&to=${start + DAY + HOUR}&bucket=hour`,
  ]);
  client.clear();
});
