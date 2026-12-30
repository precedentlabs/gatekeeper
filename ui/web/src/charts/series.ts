import type { UsageBucket } from "@gatekeeper/shared/api";

import { midnight, type UsageReport } from "../api/usage";
import { sumFields } from "../sum-fields";

export type Totals = Omit<UsageBucket, "ts" | "key">;

/** One bar. `running` marks the bucket that was still filling when the report was asked for. */
export type Slot = Totals & { ts: number; running: boolean };

const STEP = { hour: 3_600_000, day: 86_400_000 };

const FIELDS = [
  "requests",
  "tok_in",
  "tok_cache_read",
  "tok_cache_write",
  "tok_out",
  "cost_nusd",
  "queued_ms",
] as const satisfies (keyof Totals)[];

export const sumUsage = (buckets: Totals[]): Totals => sumFields(buckets, FIELDS);

export const tokensOf = (t: Totals) =>
  t.tok_in + t.tok_cache_read + t.tok_cache_write + t.tok_out;

/** The label of a grouped row. The wire type allows a `null` key, which reads "Unknown". */
export const nameOf = (key: UsageBucket["key"]) => key ?? "Unknown";

/** One row per `key` of a grouped report, the most tokens first. */
export function totalsByKey(buckets: UsageBucket[]): (Totals & Pick<UsageBucket, "key">)[] {
  return [...Map.groupBy(buckets, ({ key }) => key)]
    .map(([key, rows]) => ({ key, ...sumUsage(rows) }))
    .sort((a, b) => tokensOf(b) - tokensOf(a));
}

/** Whether the server cut the days at other midnights than the browser cut the range. */
export const followsServerDays = ({ bucket, buckets }: UsageReport) =>
  bucket === "day" && buckets.some(({ ts }) => ts !== midnight(new Date(ts), 0));

/**
 * Every bucket of the report's range, the empty ones too, with all keys added up. The server cuts
 * days in its own time zone, so the grid is anchored on a bucket it sent and tolerates the hour a
 * clock change moves.
 */
export function fillSeries(report: UsageReport): Slot[] {
  const { from, to, bucket, at, buckets } = report;
  const step = STEP[bucket];
  const anchor = buckets[0]?.ts ?? from;
  const index = (ts: number) => Math.round((ts - anchor) / step);
  let first = index(from);
  let last = index(to) - 1;
  for (const { ts } of buckets) {
    first = Math.min(first, index(ts));
    last = Math.max(last, index(ts));
  }
  const start =
    bucket === "day" && !followsServerDays(report)
      ? (i: number) => midnight(new Date(anchor), i)
      : (i: number) => anchor + i * step;
  const sent = Map.groupBy(buckets, ({ ts }) => index(ts));
  const slots: Slot[] = Array.from({ length: last - first + 1 }, (_, i) => {
    const rows = sent.get(first + i) ?? [];
    return { ts: rows.at(-1)?.ts ?? start(first + i), running: false, ...sumUsage(rows) };
  });
  slots.forEach((slot, i) => {
    slot.running = slot.ts <= at && at < (slots[i + 1]?.ts ?? start(last + 1));
  });
  return slots;
}
