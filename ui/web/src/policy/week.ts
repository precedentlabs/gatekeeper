/** Time windows as the hours of a week and back. */
import type { TimeWindow, Weekday } from "@gatekeeper/shared/api";

export const DAYS: readonly Weekday[] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/** One flag per hour of the week, from Monday 00:00. */
export type Hours = readonly boolean[];

const WEEK = 7 * 24;

const minutes = (time: string) => Number(time.slice(0, 2)) * 60 + Number(time.slice(3));

/** The start of an hour of the day or week. */
export const clock = (hour: number) => `${String(hour % 24).padStart(2, "0")}:00`;

/** Whether the grid shows the window exactly. */
export const isWholeHours = ({ from, to }: TimeWindow) => from.endsWith(":00") && to.endsWith(":00");

/** Every hour that is open for at least a part of it. */
export function toHours(windows: readonly TimeWindow[]): Hours {
  const hours = Array<boolean>(WEEK).fill(false);
  for (const { days, from, to } of windows) {
    const start = minutes(from);
    const end = minutes(to) + (minutes(to) <= start ? 24 * 60 : 0);
    for (const day of days) {
      const midnight = DAYS.indexOf(day) * 24;
      for (let hour = Math.floor(start / 60); hour * 60 < end; hour++) {
        hours[(midnight + hour) % WEEK] = true;
      }
    }
  }
  return hours;
}

/**
 * The fewest windows with exactly these hours. An evening and the morning after it are one window
 * of the evening's day, as long as it is not longer than a day.
 */
export function toWindows(hours: Hours): TimeWindow[] {
  const runs = DAYS.map((_, day) => {
    const found: { from: number; to: number }[] = [];
    for (let hour = 0; hour < 24; hour++) {
      if (!hours[day * 24 + hour]) continue;
      const last = found.at(-1);
      if (last?.to === hour) last.to = hour + 1;
      else found.push({ from: hour, to: hour + 1 });
    }
    return found;
  });
  for (const [day, today] of runs.entries()) {
    const evening = today.at(-1);
    const tomorrow = runs[(day + 1) % 7]!;
    const morning = tomorrow[0];
    if (evening?.to === 24 && morning?.from === 0 && morning.to <= evening.from) {
      evening.to = morning.to;
      tomorrow.shift();
    }
  }
  const windows = new Map<string, TimeWindow>();
  for (const [day, today] of runs.entries()) {
    for (const run of today) {
      const from = clock(run.from);
      const to = clock(run.to);
      const same = windows.get(from + to);
      if (same) same.days.push(DAYS[day]!);
      else windows.set(from + to, { days: [DAYS[day]!], from, to });
    }
  }
  return [...windows.values()];
}
