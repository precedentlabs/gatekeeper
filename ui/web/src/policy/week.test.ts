import type { TimeWindow, Weekday } from "@gatekeeper/shared/api";
import { expect, test } from "vitest";

import { DAYS, isWholeHours, toHours, toWindows } from "./week";

const window = (days: Weekday[], from: string, to: string): TimeWindow => ({ days, from, to });
const WORKDAYS = DAYS.slice(0, 5);

/** Open hours as "mon 8". */
const open = (windows: TimeWindow[]) =>
  toHours(windows).flatMap((on, i) => (on ? [`${DAYS[Math.floor(i / 24)]} ${i % 24}`] : []));

test.each<[string, TimeWindow[], string[]]>([
  ["single", [window(["mon"], "08:00", "10:00")], ["mon 8", "mon 9"]],
  ["several days", [window(["mon", "fri"], "08:00", "09:00")], ["mon 8", "fri 8"]],
  ["until midnight", [window(["tue"], "22:00", "00:00")], ["tue 22", "tue 23"]],
  ["over midnight", [window(["tue"], "23:00", "01:00")], ["tue 23", "wed 0"]],
  ["over the end of the week", [window(["sun"], "23:00", "01:00")], ["mon 0", "sun 23"]],
  ["with minutes", [window(["mon"], "08:30", "10:15")], ["mon 8", "mon 9", "mon 10"]],
])("hours of a window: %s", (_, windows, hours) => {
  expect(open(windows)).toEqual(hours);
});

test.each<[string, TimeWindow[]]>([
  ["none", []],
  ["single", [window(["mon"], "08:00", "18:00")]],
  ["several days", [window(["mon", "wed", "fri"], "08:00", "18:00")]],
  ["two in a day", [window(["mon"], "08:00", "12:00"), window(["mon"], "13:00", "18:00")]],
  ["full day", [window(["sat"], "00:00", "00:00")]],
  ["full week", [window([...DAYS], "00:00", "00:00")]],
  ["over midnight", [window(WORKDAYS, "22:00", "06:00")]],
  ["over the end of the week", [window(["sun"], "22:00", "06:00")]],
  ["over midnight every day", [window([...DAYS], "22:00", "06:00")]],
  ["24 hours from the morning", [window(["mon"], "08:00", "08:00")]],
])("the grid gives back the same windows: %s", (_, windows) => {
  expect(windows.every(isWholeHours)).toBe(true);
  expect(toWindows(toHours(windows))).toEqual(windows);
});

test.each<[string, TimeWindow[], TimeWindow[]]>([
  [
    "touching windows are joined",
    [window(["mon"], "22:00", "00:00"), window(["tue"], "00:00", "06:00")],
    [window(["mon"], "22:00", "06:00")],
  ],
  [
    "more than a day is split",
    [window(["mon"], "08:00", "00:00"), window(["tue"], "00:00", "10:00")],
    [window(["mon"], "08:00", "00:00"), window(["tue"], "00:00", "10:00")],
  ],
  [
    "a full day after an open evening stays a full day",
    [window(["fri"], "22:00", "06:00"), window(["sat"], "00:00", "00:00")],
    [window(["fri"], "22:00", "00:00"), window(["sat"], "00:00", "00:00")],
  ],
])("%s", (_, windows, expected) => {
  expect(toWindows(toHours(windows))).toEqual(expected);
  expect(open(expected)).toEqual(open(windows));
});

test.each([
  ["08:00", "18:00", true],
  ["08:30", "18:00", false],
  ["08:00", "18:15", false],
])("%s to %s fits the grid: %s", (from, to, fits) => {
  expect(isWholeHours(window(["mon"], from, to))).toBe(fits);
});
