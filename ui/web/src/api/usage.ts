import type { UsageBucket, UsageGroup, UsageQuery } from "@gatekeeper/shared/api";

import { useGet } from "./query";

/** Also the cache key: round `from` and `to`, or every render asks again. */
export const usageParams = ({ from, to, bucket }: UsageQuery) =>
  new URLSearchParams({ from: String(from), to: String(to), bucket });

export const useUsage = (query: UsageQuery, groupBy: UsageGroup) =>
  useGet<UsageBucket[]>(`admin/usage?${usageParams(query)}&group_by=${groupBy}`);
