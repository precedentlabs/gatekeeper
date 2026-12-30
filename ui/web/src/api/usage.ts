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
 * The range for the ledger, which answers with every day of the server that a query touches, whole.
 * It starts and ends half a day around a time within the first and the last of them: the last is now,
 * or 10:00 UTC, when every server from UTC-10 to UTC+13 has the date that was chosen.
 */
function resolveLedgerRange(range: Range, now: number): UsageQuery {
  const [first, last] =
    typeof range === "string"
      ? [now - (DAYS[range] - 1) * 24 * HOUR, now]
      : [Date.parse(range.from) + 10 * HOUR, Date.parse(range.to) + 10 * HOUR];
  return { from: first - HALF_DAY, to: last + HALF_DAY, bucket: "day" };
}

/**
 * A relative range is resolved at every fetch, so a tab left open never shows an old span. `ledger`:
 * the path answers from the service's ledger.
 */
export const useReport = (
  path: "me/usage" | `${Base}usage`,
  range: Range,
  groupBy?: ReportGroup,
  ledger = false,
) =>
  useQuery({
    queryKey: [path, range, groupBy, ledger],
    queryFn: async ({ signal }): Promise<UsageReport> => {
      const at = Date.now();
      const query = (ledger ? resolveLedgerRange : resolveRange)(range, at);
      const params = new URLSearchParams({
        from: String(ledger ? query.from + HALF_DAY : query.from),
        // The end is not part of the range.
        to: String(ledger ? query.to - HALF_DAY + 1 : query.to),
        bucket: query.bucket,
      });
      if (groupBy) params.set("group_by", groupBy);
      const buckets = await api.get<UsageBucket[]>(`${path}?${params}`, signal);
      return { ...query, at, buckets };
    },
    refetchInterval: typeof range === "string" && 60_000,
  });

export const useUsage = (range: Range, groupBy: ReportGroup, ledger?: boolean) =>
  useReport(`${useContext(ScopeContext)}usage`, range, groupBy, ledger);
