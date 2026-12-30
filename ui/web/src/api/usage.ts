import type { UsageBucket, UsageGroup, UsageQuery } from "@gatekeeper/shared/api";
import { useQuery } from "@tanstack/react-query";
import { useContext } from "react";

import { api } from "./client";
import { type Base, ScopeContext } from "./scope";

/** A span ending now, or whole days of the browser's time zone as `YYYY-MM-DD`, both included. */
export type Range = "24h" | "7d" | "30d" | { from: string; to: string };

/** The answer with the query that produced it, asked at `at`. */
export type UsageReport = UsageQuery & { at: number; buckets: UsageBucket[] };

const HOUR = 3_600_000;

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
    const days = range === "7d" ? 7 : 30;
    return { from: midnight(today, 1 - days), to: midnight(today, 1), bucket: "day" };
  }
  const from = midnightOf(range.from, 0);
  const to = midnightOf(range.to, 1);
  return { from, to, bucket: to - from > 49 * HOUR ? "day" : "hour" };
}

/** A relative range is resolved at every fetch, so a tab left open never shows an old span. */
export const useReport = (path: "me/usage" | `${Base}usage`, range: Range, groupBy?: UsageGroup) =>
  useQuery({
    queryKey: [path, range, groupBy],
    queryFn: async ({ signal }): Promise<UsageReport> => {
      const at = Date.now();
      const query = resolveRange(range, at);
      const params = new URLSearchParams({
        from: String(query.from),
        to: String(query.to),
        bucket: query.bucket,
      });
      if (groupBy) params.set("group_by", groupBy);
      const buckets = await api.get<UsageBucket[]>(`${path}?${params}`, signal);
      return { ...query, at, buckets };
    },
    refetchInterval: typeof range === "string" && 60_000,
  });

export const useUsage = (range: Range, groupBy: UsageGroup) =>
  useReport(`${useContext(ScopeContext)}usage`, range, groupBy);
