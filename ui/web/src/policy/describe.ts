/** Block settings as the short texts of a block's rows. */
import type { BlockSettings, Limit, Qos, TimeWindow, Weekday } from "@gatekeeper/shared/api";
import { formatCount } from "@gatekeeper/shared/format";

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

const describeLimit = (limit: Limit | null) =>
  limit === null ? null : limit === "unlimited" ? "unlimited" : formatCount(limit);

function describeWindows(windows: BlockSettings["windows"]): string | null {
  if (windows === null) return null;
  if (windows === "any") return "any time";
  const [first, ...others] = windows;
  if (!first) return "never";
  const more = others.length > 0 ? ` +${others.length} more` : "";
  return describeWindow(first) + more;
}

/** One row per setting; a `null` value is inherited. */
export const describeSettings = (settings: BlockSettings): [label: string, value: string | null][] => [
  ["Requests/min", describeLimit(settings.rpm)],
  ["Running at once", describeLimit(settings.concurrency)],
  ["Time", describeWindows(settings.windows)],
  ["QoS class", settings.qos && QOS_NAMES[settings.qos]],
];
