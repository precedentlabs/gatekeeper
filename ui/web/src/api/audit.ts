import type { AccessReview, AuditEvent, AuditPage } from "@gatekeeper/shared/api";
import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { useContext } from "react";

import { API, api } from "./client";
import { useAdminGet } from "./query";
import { type Base, ScopeContext } from "./scope";

/** The most the server returns in one page. */
const PAGE = 200;

/** After 2000 warnings only the next page of each kind is read, which `truncated` reports. */
const MAX_WARNING_PAGES = 10;

export const WARNING_DAYS = 7;

const auditPage = (base: Base, params: URLSearchParams, signal: AbortSignal) =>
  api.get<AuditPage>(`${base}audit?${params}`, signal);

/** `params` is asked at every fetch, so that a relative range never goes stale. */
export const useAuditLog = (key: string, params: () => URLSearchParams) => {
  const base = useContext(ScopeContext);
  return useInfiniteQuery({
    queryKey: [`${base}audit`, key],
    queryFn: ({ pageParam, signal }) => {
      const query = params();
      query.set("limit", String(PAGE));
      if (pageParam !== null) query.set("before", String(pageParam));
      return auditPage(base, query, signal);
    },
    initialPageParam: null as number | null,
    getNextPageParam: (page) => page.next_before,
  });
};

export type Warnings = {
  events: AuditEvent[];
  from: number;
  truncated: boolean;
  /** The kinds with more warnings than `events` holds. */
  incomplete: string[];
};

/** The warnings of the last `WARNING_DAYS` days, newest first within each kind. */
export const useWarnings = (kinds: string[]) => {
  const base = useContext(ScopeContext);
  return useQuery({
    queryKey: [`${base}audit`, "warnings"],
    queryFn: async ({ signal }): Promise<Warnings> => {
      const from = Date.now() - WARNING_DAYS * 86_400_000;
      const params = new URLSearchParams({
        severity: "warning",
        from: String(from),
        limit: String(PAGE),
      });
      const events: AuditEvent[] = [];
      for (let pages = 0; pages < MAX_WARNING_PAGES; pages++) {
        const page = await auditPage(base, params, signal);
        events.push(...page.events);
        if (page.next_before === null) return { events, from, truncated: false, incomplete: [] };
        params.set("before", String(page.next_before));
      }
      // A flood of one kind must not hide the others.
      const older = await Promise.all(
        kinds.map((kind) => {
          const query = new URLSearchParams(params);
          query.set("kind", kind);
          return auditPage(base, query, signal);
        }),
      );
      return {
        events: events.concat(older.flatMap((page) => page.events)),
        from,
        truncated: true,
        incomplete: kinds.filter((_, i) => older[i]!.next_before !== null),
      };
    },
  });
};

export const useAccessReview = () => useAdminGet<AccessReview>("access-review");

/** Downloads are plain links, so that the browser streams them to disk. */
export const auditDownloadUrl = (base: Base, params: URLSearchParams) =>
  `${API}${base}audit.jsonl${params.size === 0 ? "" : `?${params}`}`;

export const accessReviewCsvUrl = (base: Base) => `${API}${base}access-review.csv`;
