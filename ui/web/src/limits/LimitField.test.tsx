// @vitest-environment jsdom
import type { Limit } from "@gatekeeper/shared/api";
import "@gatekeeper/shared/jsdom-stubs";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { LimitField, type LimitUnit } from "./LimitField";

afterEach(cleanup);

/** Keeps the limit it is given, as the policy does, so that a text sees the limit before it. */
function Harness({
  unit,
  start,
  min,
  onChange,
}: {
  unit: LimitUnit;
  start: number;
  min?: number;
  onChange: (value: Limit) => void;
}) {
  const [value, setValue] = useState<Limit>(start);
  return (
    <LimitField
      label="Limit"
      unit={unit}
      inherit={false}
      value={value}
      initial={start}
      min={min}
      onChange={(next) => {
        onChange(next);
        setValue(next);
      }}
    />
  );
}

function show(unit: LimitUnit, start: number, min?: number) {
  const onChange = vi.fn<(value: Limit) => void>();
  render(<Harness unit={unit} start={start} min={min} onChange={onChange} />);
  return {
    onChange,
    input: () => screen.getByLabelText<HTMLInputElement>("Limit, value"),
    alert: () => screen.queryByRole("alert")?.textContent ?? null,
  };
}

/** Per unit, the amount the field starts with and a valid amount typed before the case. */
const START: Record<LimitUnit, { start: number; valid: string }> = {
  count: { start: 4, valid: "7" },
  tokens: { start: 1_000_000, valid: "7000000" },
  usd: { start: 500_000_000, valid: "1" },
};

const COUNT_ERROR = "Enter a whole number from 1 to 4,294,967,295.";
const TOKENS_ERROR = "Enter a whole number from 1 to 9,007,199,254,740,991.";

/** A refused text (`error`) leaves the limit it replaced, the amount from before typing. */
const cases: { unit: LimitUnit; typed: string; min?: number; stored?: number; error?: string }[] = [
  { unit: "count", typed: "12", stored: 12 },
  { unit: "count", typed: "4294967295", stored: 4294967295 },
  { unit: "count", typed: "4294967296", error: COUNT_ERROR },
  { unit: "count", typed: "0", error: COUNT_ERROR },
  { unit: "count", typed: "0", min: 0, stored: 0 },
  { unit: "tokens", typed: "10000000", stored: 10_000_000 },
  { unit: "tokens", typed: "9007199254740991", stored: Number.MAX_SAFE_INTEGER },
  { unit: "tokens", typed: "9007199254740992", error: TOKENS_ERROR },
  { unit: "tokens", typed: "0", error: TOKENS_ERROR },
  { unit: "usd", typed: "2.50", stored: 2_500_000 },
  { unit: "usd", typed: "9007199254.740991", stored: Number.MAX_SAFE_INTEGER },
  { unit: "usd", typed: "9007199254.740992", error: "Amount is too large" },
  { unit: "usd", typed: "0", error: "Enter an amount above 0." },
  { unit: "usd", typed: "", error: "Enter an amount above 0." },
  { unit: "usd", typed: "2,50", error: "Enter an amount such as 2.50" },
];

test("typed text is stored in the unit's form; invalid text keeps the earlier limit", () => {
  for (const { unit, typed, min, stored, error } of cases) {
    const { start, valid } = START[unit];
    const field = show(unit, start, min);
    fireEvent.change(field.input(), { target: { value: valid } });
    fireEvent.change(field.input(), { target: { value: typed } });
    const message = `${unit} typed "${typed}" after "${valid}"`;
    expect(field.onChange.mock.lastCall?.[0], message).toBe(stored ?? start);
    expect(field.input().value, message).toBe(typed);
    expect(field.alert(), message).toBe(error ?? null);
    cleanup();
  }
});

test("a money limit shows the stored amount again once the field is left", () => {
  const field = show("usd", 2_500_000);
  expect(field.input().value).toBe("2.5");
  fireEvent.change(field.input(), { target: { value: "2.50" } });
  expect(field.input().value).toBe("2.50");
  fireEvent.blur(field.input());
  expect(field.input().value).toBe("2.5");
  // A refused text goes too: outside a form nothing would stop the stored amount from being saved.
  fireEvent.change(field.input(), { target: { value: "1,000" } });
  fireEvent.blur(field.input());
  expect(field.input().value).toBe("2.5");
});

test("Inherit is offered only where the limit may inherit; Unlimited and Value store", async () => {
  const user = userEvent.setup();
  const inheriting = vi.fn<(value: Limit | null) => void>();
  render(
    <LimitField label="Limit" unit="count" inherit value={7} initial={60} onChange={inheriting} />,
  );
  await user.click(screen.getByRole("combobox", { name: "Limit" }));
  expect(screen.getByRole("option", { name: "Inherit" })).toBeTruthy();
  await user.click(screen.getByRole("option", { name: "Inherit" }));
  expect(inheriting).toHaveBeenLastCalledWith(null);
  await user.click(screen.getByRole("combobox", { name: "Limit" }));
  await user.click(screen.getByRole("option", { name: "Unlimited" }));
  expect(inheriting).toHaveBeenLastCalledWith("unlimited");
  cleanup();

  const fixed = vi.fn<(value: Limit) => void>();
  render(
    <LimitField
      label="Limit"
      unit="count"
      inherit={false}
      value="unlimited"
      initial={60}
      onChange={fixed}
    />,
  );
  await user.click(screen.getByRole("combobox", { name: "Limit" }));
  expect(screen.queryByRole("option", { name: "Inherit" })).toBeNull();
  await user.click(screen.getByRole("option", { name: "Value" }));
  expect(fixed).toHaveBeenLastCalledWith(60);
});
