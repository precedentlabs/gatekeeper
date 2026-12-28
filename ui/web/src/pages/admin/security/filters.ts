/** The log filters as the page address keeps them and as the server takes them. */

import { midnight } from "../../../api/usage";

export const RANGES = {
  "24h": { label: "Last 24 hours", days: 1 },
  "7d": { label: "Last 7 days", days: 7 },
  "30d": { label: "Last 30 days", days: 30 },
} as const;

/** An empty string is no filter. `from` and `to` are days and count only with `range: "custom"`. */
export type Filters = {
  range: "" | keyof typeof RANGES | "custom";
  from: string;
  to: string;
  kind: string;
  severity: "" | "info" | "warning";
  user: string;
  ip: string;
};

export function parseFilters(params: URLSearchParams): Filters {
  const text = (name: string) => params.get(name)?.trim() ?? "";
  const range = text("range");
  const severity = text("severity");
  const user = text("user");
  const date = (name: string) => {
    const value = text(name);
    // The round trip drops a day that does not exist.
    const real =
      /^\d{4}-\d{2}-\d{2}$/.test(value) && new Date(value).toJSON()?.startsWith(value) === true;
    return range === "custom" && real ? value : "";
  };
  return {
    range: range === "custom" || Object.hasOwn(RANGES, range) ? (range as Filters["range"]) : "",
    from: date("from"),
    to: date("to"),
    kind: text("kind"),
    severity: severity === "info" || severity === "warning" ? severity : "",
    user: /^\d+$/.test(user) ? user : "",
    ip: text("ip"),
  };
}

export const filterParams = (filters: Record<string, string>) =>
  new URLSearchParams(Object.entries(filters).filter(([, value]) => value !== ""));

/** The query of `/admin/audit` and its download. `to` is exclusive, so it takes the whole day. */
export function apiParams({ range, from, to, kind, severity, user, ip }: Filters, now: number) {
  const since =
    range === "custom"
      ? from && String(midnight(new Date(`${from}T00:00`), 0))
      : range && String(now - RANGES[range].days * 86_400_000);
  return filterParams({
    from: since,
    to: to && String(midnight(new Date(`${to}T00:00`), 1)),
    kind,
    severity,
    user_id: user,
    ip,
  });
}
