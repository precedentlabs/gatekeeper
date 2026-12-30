/** Block settings as the short texts of a block's rows. */
import type { BlockSettings, Limit, Qos, TimeWindow, Weekday } from "@gatekeeper/shared/api";
import { formatCount, formatTokens } from "@gatekeeper/shared/format";
import { formatUsd } from "@gatekeeper/shared/money";

import { DAYS } from "./week";

export const DAY_NAMES: Record<Weekday, string> = {
  mon: "Monday",
  tue: "Tuesday",
  wed: "Wednesday",
  thu: "Thursday",
  fri: "Friday",
  sat: "Saturday",
  sun: "Sunday",
};

export const QOS_NAMES: Record<Qos, string> = { high: "High", normal: "Normal", low: "Low" };

export const shortDay = (day: Weekday) => DAY_NAMES[day].slice(0, 3);

/** The settings of a new block. */
export const INHERIT_ALL: BlockSettings = {
  rpm: null,
  concurrency: null,
  windows: null,
  qos: null,
  budget: null,
  tokens_in: null,
  tokens_out: null,
  all_models: false,
  counting: "per_member",
};

/** "Mon–Fri", "Sat, Sun", "Daily" */
function describeDays(days: readonly Weekday[]): string {
  if (DAYS.every((day) => days.includes(day))) return "Daily";
  const runs: Weekday[][] = [];
  for (const [i, day] of DAYS.entries()) {
    if (!days.includes(day)) continue;
    const last = runs.at(-1);
    if (last?.at(-1) === DAYS[i - 1] && last) last.push(day);
    else runs.push([day]);
  }
  return runs
    .flatMap((run) =>
      run.length > 2 ? [`${shortDay(run[0]!)}–${shortDay(run.at(-1)!)}`] : run.map(shortDay),
    )
    .join(", ");
}

const describeWindow = ({ days, from, to }: TimeWindow) =>
  `${describeDays(days)} ${from === "00:00" && to === "00:00" ? "all day" : `${from}–${to}`}`;

const describeLimit = (limit: Limit | null, format = formatCount) =>
  limit === null ? null : limit === "unlimited" ? "unlimited" : format(limit);

/** Each monthly limit in short, such as "$500", "10M in" and "2M out". */
export function monthlyLimits(
  { budget, tokens_in, tokens_out }: Pick<BlockSettings, "budget" | "tokens_in" | "tokens_out">,
  format = formatTokens,
): string[] {
  const parts = [
    budget === "unlimited" ? "unlimited budget" : describeLimit(budget, formatUsd),
    tokens_in && `${describeLimit(tokens_in, format)} in`,
    tokens_out && `${describeLimit(tokens_out, format)} out`,
  ];
  return parts.filter((part) => typeof part === "string");
}

function describeWindows(windows: BlockSettings["windows"], inFull: boolean): string | null {
  if (windows === null) return null;
  if (windows === "any") return "any time";
  if (inFull && windows.length > 1) return windows.map(describeWindow).join(" and ");
  const [first, ...others] = windows;
  if (!first) return "never";
  const more = others.length > 0 ? ` +${others.length} more` : "";
  return describeWindow(first) + more;
}

type Row = [label: string, value: string | null];

/**
 * One row per setting; a `null` value is inherited. Without `inFull` only one window is named and
 * the monthly limits share a row, with rounded token counts.
 */
export const describeSettings = (settings: BlockSettings, inFull = false): Row[] => {
  const monthly: Row[] = inFull
    ? [
        ["Budget per month", describeLimit(settings.budget, formatUsd)],
        ["Input tokens per month", describeLimit(settings.tokens_in)],
        ["Output tokens per month", describeLimit(settings.tokens_out)],
      ]
    : [["Per month", monthlyLimits(settings).join(", ") || null]];
  return [
    ["Requests/min", describeLimit(settings.rpm)],
    ["Running at once", describeLimit(settings.concurrency)],
    ...monthly,
    ["Time", describeWindows(settings.windows, inFull)],
    ["Priority class", settings.qos && QOS_NAMES[settings.qos]],
  ];
};

/** With what a block shows at its connection points instead of in a row. */
const allRows = (settings: BlockSettings): Row[] => [
  ...describeSettings(settings, true),
  ["All models", settings.all_models ? "yes" : "no"],
  ["Count limits", settings.counting === "shared" ? "shared" : "per member"],
];

/** What differs, such as "Requests/min 10 → 20"; without `before`, what a new block sets. */
export function describeChanges(before: BlockSettings | undefined, after: BlockSettings): string[] {
  const old = allRows(before ?? INHERIT_ALL);
  return allRows(after).flatMap(([label, value], i) => {
    const was = old[i]![1];
    if (value === was) return [];
    return [`${label} ${before ? `${was ?? "inherits"} → ` : ""}${value ?? "inherits"}`];
  });
}
