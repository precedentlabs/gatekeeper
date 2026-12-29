// @vitest-environment jsdom
import type { UsageBucket } from "@gatekeeper/shared/api";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { cloneElement, type ReactElement } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import type { UsageReport } from "../api/usage";
import { RangePicker } from "./RangePicker";

// Before the imports: modules create date formatters when they load.
vi.hoisted(() => vi.stubEnv("TZ", "Europe/Berlin"));

vi.mock("recharts", async (original) => ({
  ...(await original<typeof import("recharts")>()),
  // jsdom has no layout to measure.
  ResponsiveContainer: ({ children }: { children: ReactElement<{ width: number; height: number }> }) =>
    cloneElement(children, { width: 1000, height: 220 }),
}));

beforeEach(() => {
  vi.stubEnv("TZ", "Europe/Berlin");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(2026, 11, 28, 15));
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllEnvs();
});

test.each([
  ["From", "0002-12-03", false],
  ["From", "0202-12-03", false],
  ["From", "2016-12-29", false],
  ["From", "2016-12-30", true],
  ["From", "2026-12-21", false],
  ["From", "", false],
  ["From", "2026-12-20", true],
  ["To", "2026-12-09", false],
  ["To", "2026-12-10", true],
  ["To", "2026-12-28", true],
  ["To", "2026-12-29", false],
  ["To", "20266-12-28", false],
])("a custom range with %s = %j is passed on: %s", (end, value, passed) => {
  const onChange = vi.fn();
  const range = { from: "2026-12-10", to: "2026-12-20" };
  render(<RangePicker value={range} onChange={onChange} />);
  fireEvent.change(screen.getByLabelText(end), { target: { value } });
  expect(onChange.mock.calls).toEqual(passed ? [[{ ...range, [end.toLowerCase()]: value }]] : []);
});

const row: Omit<UsageBucket, "ts"> = {
  key: null,
  requests: 1,
  tok_in: 1_300_000,
  tok_cache_read: 0,
  tok_cache_write: 1_300_000,
  tok_out: 0,
  cost_nusd: 1_700_000_000,
  queued_ms: 0,
};

/** The tick labels of each chart's axis after rendering one day of usage from `midnight` on. */
async function renderDay(midnight: string, axis: "x" | "y", at = 0) {
  // The date formats take the time zone they are created in.
  vi.resetModules();
  const { UsageCharts } = await import("./UsageCharts");
  const from = Date.parse(midnight);
  const to = from + 86_400_000;
  const report: UsageReport = { from, to, bucket: "day", at, buckets: [{ ...row, ts: from }] };
  const { container } = render(<UsageCharts report={report} />);
  return [...container.querySelectorAll(`.recharts-${axis}Axis-tick-labels`)].map((labels) =>
    [...labels.querySelectorAll("text")].map((label) => label.textContent),
  );
}

test("axes have even ticks that reach the highest stack", async () => {
  expect((await renderDay("2026-12-19T23:00Z", "y")).slice(0, 2)).toEqual([
    ["0M", "1M", "2M", "3M"],
    ["$0.00", "$0.50", "$1.00", "$1.50", "$2.00"],
  ]);
});

test.each([
  ["Berlin", "Europe/Berlin", "2026-12-19T23:00Z", false],
  ["UTC", "Pacific/Auckland", "2026-12-20T00:00Z", true],
  ["Los Angeles", "Asia/Kolkata", "2026-12-20T08:00Z", true],
  ["Auckland", "Pacific/Auckland", "2026-12-19T11:00Z", false],
  ["Honolulu", "Europe/Berlin", "2026-12-20T10:00Z", true],
])("a day of a server in %s keeps its date in %s", async (_, browser, midnight, partial) => {
  vi.stubEnv("TZ", browser);
  expect((await renderDay(midnight, "x"))[0]).toEqual(["Dec 20"]);
  expect(screen.queryByText(/server's time zone/) !== null).toBe(partial);
});

test.each([
  ["running", Date.UTC(2026, 11, 20, 12), true],
  ["past", Date.UTC(2026, 11, 28, 12), false],
])("the lighter bar is explained when there is one: %s range", async (_, at, explained) => {
  await renderDay("2026-12-19T23:00Z", "x", at);
  expect(screen.queryByText(/still in progress/) !== null).toBe(explained);
});
