import type { BlockSettings, TimeWindow } from "@gatekeeper/shared/api";
import { expect, test } from "vitest";

import { describeSettings } from "./describe";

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
