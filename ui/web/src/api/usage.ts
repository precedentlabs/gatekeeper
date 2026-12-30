import type { UsageBucket, UsageGroup, UsageQuery } from "@gatekeeper/shared/api";
import { useQuery } from "@tanstack/react-query";
import { useContext } from "react";

import { api } from "./client";
import { type Base, ScopeContext } from "./scope";

/**
 * A span ending now, or whole days as `YYYY-MM-DD`, both included: of the browser's time zone, but of
 * the server's for the service's ledger.
 */
export type Range = "24h" | "7d" | "30d" | { from: string; to: string };

/** What a report's sums are split by; the service's has tenants where a tenant's has users. */
export type ReportGroup = UsageGroup | "tenant";

/** The answer with the range it covers, asked at `at`. */
export type UsageReport = UsageQuery & { at: number; buckets: UsageBucket[] };

const HOUR = 3_600_000;
const HALF_DAY = 12 * HOUR;
const DAYS = { "24h": 1, "7d": 7, "30d": 30 };

/** Local midnight `days` after the day of `date`. */
export const midnight = (date: Date, days: number) =>
  new Date(date.getFullYear(), date.getMonth(), date.getDate() + days).getTime();

/** Local midnight `days` after `day`, the value of a date input. */
export const midnightOf = (day: string, days: number) => midnight(new Date(`${day}T00:00`), days);

/** `YYYY-MM-DD` of the local day, the value of a date input. */
export const dateInput = new Intl.DateTimeFormat("sv-SE");

export function resolveRange(range: Range, now: number): UsageQuery {
  if (range === "24h") {
    const to = Math.ceil(now / HOUR) * HOUR;
    return { from: to - 24 * HOUR, to, bucket: "hour" };
  }
  if (typeof range === "string") {
    const today = new Date(now);
    return { from: midnight(today, 1 - DAYS[range]), to: midnight(today, 1), bucket: "day" };
  }
  const from = midnightOf(range.from, 0);
  const to = midnightOf(range.to, 1);
  return { from, to, bucket: to - from > 49 * HOUR ? "day" : "hour" };
}

/**
 * What to ask the ledger for, which answers with every day of the server that a query touches, whole:
 * from a time within the first of them to one within the last. The last is now, or 10:00 UTC, when
 * every server from UTC-10 to UTC+13 has the date that was chosen.
 */
function resolveLedgerRange(range: Range, now: number): UsageQuery {
  const [first, last] =
    typeof range === "string"
      ? [now - (DAYS[range] - 1) * 24 * HOUR, now]
      : [Date.parse(range.from) + 10 * HOUR, Date.parse(range.to) + 10 * HOUR];
  // The end is not part of the range.
  return { from: first, to: last + 1, bucket: "day" };
}

/** A relative range is resolved at every fetch, so a tab left open never shows an old span. */
export const useReport = (
  path: "me/usage" | `${Base}usage`,
  range: Range,
  groupBy?: ReportGroup,
) =>
  useQuery({
    queryKey: [path, range, groupBy],
    queryFn: async ({ signal }): Promise<UsageReport> => {
      const at = Date.now();
      const ledger = path === "service/usage";
      const { from, to, bucket } = (ledger ? resolveLedgerRange : resolveRange)(range, at);
      const params = new URLSearchParams({ from: String(from), to: String(to), bucket });
      if (groupBy) params.set("group_by", groupBy);
      const buckets = await api.get<UsageBucket[]>(`${path}?${params}`, signal);
      // The ledger's days are whole, so what is shown goes half a day further than the two times.
      const shown = ledger ? { from: from - HALF_DAY, to: to - 1 + HALF_DAY } : { from, to };
      return { ...shown, bucket, at, buckets };
    },
    refetchInterval: typeof range === "string" && 60_000,
  });

export const useUsage = (range: Range, groupBy: ReportGroup) =>
  useReport(`${useContext(ScopeContext)}usage`, range, groupBy);
