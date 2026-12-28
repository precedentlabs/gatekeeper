// @vitest-environment jsdom
import type { TimeWindow } from "@gatekeeper/shared/api";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

import { WeekGrid } from "./WeekGrid";

afterEach(cleanup);

const EXACT: TimeWindow = { days: ["wed"], from: "08:30", to: "09:45" };

function show(defaultValue: TimeWindow[]) {
  const onChange = vi.fn<(windows: TimeWindow[]) => void>();
  render(<WeekGrid defaultValue={defaultValue} timezone="Europe/Berlin" onChange={onChange} />);
  return { onChange, last: () => onChange.mock.lastCall?.[0] };
}

const cell = (name: string) => screen.getByRole("gridcell", { name });

function drag(from: string, to: string) {
  fireEvent.pointerDown(cell(from), { button: 0 });
  fireEvent.pointerEnter(cell(to));
  fireEvent.pointerUp(document.body);
}

test("dragging opens a rectangle of hours; an evening and the next morning are one window", () => {
  const { last } = show([EXACT]);
  drag("Monday 22:00", "Friday 23:00");
  // Backwards, from the last cell to the first.
  drag("Saturday 05:00", "Tuesday 00:00");
  expect(last()).toEqual([
    { days: ["mon", "tue", "wed", "thu", "fri"], from: "22:00", to: "06:00" },
    EXACT,
  ]);
});

test("dragging from an open hour closes", () => {
  const { last } = show([{ days: ["mon"], from: "08:00", to: "18:00" }]);
  drag("Monday 12:00", "Monday 12:00");
  expect(last()).toEqual([
    { days: ["mon"], from: "08:00", to: "12:00" },
    { days: ["mon"], from: "13:00", to: "18:00" },
  ]);
});

test("the keyboard moves, toggles and paints; a day name toggles the day", async () => {
  const user = userEvent.setup();
  const { last } = show([]);
  expect(screen.getByText(/^Never open/)).toBeTruthy();
  cell("Monday 00:00").focus();
  await user.keyboard("{ArrowDown}{ArrowRight} {Shift>}{ArrowRight}{/Shift}");
  expect(document.activeElement).toBe(cell("Tuesday 02:00"));
  expect(last()).toEqual([{ days: ["tue"], from: "01:00", to: "03:00" }]);
  await user.click(screen.getByRole("button", { name: "Tuesday, whole day" }));
  expect(last()).toEqual([{ days: ["tue"], from: "00:00", to: "00:00" }]);
  await user.click(screen.getByRole("button", { name: "Tuesday, whole day" }));
  expect(last()).toEqual([]);
});

test("times with minutes are a row that stays editable, also at a full hour", async () => {
  const user = userEvent.setup();
  const { last } = show([EXACT]);
  expect(cell("Wednesday 08:00").getAttribute("aria-selected")).toBe("false");
  fireEvent.change(screen.getByLabelText("From"), { target: { value: "08:00" } });
  fireEvent.change(screen.getByLabelText("To"), { target: { value: "10:00" } });
  await user.click(screen.getByRole("button", { name: "Monday" }));
  expect(last()).toEqual([{ days: ["mon", "wed"], from: "08:00", to: "10:00" }]);
  await user.click(screen.getByRole("button", { name: "Remove these times" }));
  expect(last()).toEqual([]);
});
