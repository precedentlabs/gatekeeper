import type { BlockSettings, TimeWindow } from "@gatekeeper/shared/api";
import { expect, test } from "vitest";

import { INHERIT_ALL, describeChanges, describeSettings } from "./describe";

const NIGHTS: TimeWindow = {
  days: ["mon", "tue", "wed", "thu", "fri"],
  from: "22:00",
  to: "06:00",
};
const WEEKEND: TimeWindow = { days: ["sat", "sun"], from: "00:00", to: "00:00" };

test.each<[BlockSettings["windows"], string | null]>([
  [null, null],
  ["any", "any time"],
  [[], "never"],
  [[NIGHTS], "Mon–Fri 22:00–06:00"],
  [[WEEKEND], "Sat, Sun all day"],
  [[NIGHTS, WEEKEND], "Mon–Fri 22:00–06:00 +1 more"],
])("time row of %j", (windows, text) => {
  const settings: BlockSettings = {
    rpm: null,
    concurrency: null,
    windows,
    qos: null,
    budget: null,
    tokens_in: null,
    tokens_out: null,
    all_models: false,
    counting: "per_member",
  };
  expect(new Map(describeSettings(settings)).get("Time")).toBe(text);
});

test.each<[Partial<BlockSettings>, string | null]>([
  [{}, null],
  [{ budget: 500_000_000, tokens_in: 10_000_000, tokens_out: 2_000_000 }, "$500, 10M in, 2M out"],
  [{ budget: 2_500_000 }, "$2.5"],
  [{ tokens_out: 800 }, "800 out"],
  [
    { budget: "unlimited", tokens_in: "unlimited", tokens_out: "unlimited" },
    "unlimited budget, unlimited in, unlimited out",
  ],
])("per month row of %j", (limits, text) => {
  const rows = new Map(describeSettings({ ...INHERIT_ALL, ...limits }));
  expect(rows.get("Per month")).toBe(text);
});

test("the audit text names each monthly limit, with every digit", () => {
  const before = { ...INHERIT_ALL, budget: 500_000_000, tokens_in: 1_000_000 };
  // Rounded as in a block's row, both input limits would read "1M" and the change be lost.
  const after = { ...INHERIT_ALL, tokens_in: 1_040_000, tokens_out: "unlimited" as const };
  expect(describeChanges(before, after)).toEqual([
    "Budget per month $500 → inherits",
    "Input tokens per month 1,000,000 → 1,040,000",
    "Output tokens per month inherits → unlimited",
  ]);
  expect(describeChanges(undefined, before)).toEqual([
    "Budget per month $500",
    "Input tokens per month 1,000,000",
  ]);
});
