import type { MonthlyLimit } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { OctagonAlert, TriangleAlert } from "lucide-react";
import { expect, test } from "vitest";

import { limitView, monthlyView } from "./view";

test.each([
  ["unlimited", null, "Unlimited", null, "neutral"],
  ["limited", { limit: 60, used: 12 }, "12 of 60", 0.2, "neutral"],
  ["nearly used up", { limit: 10, used: 8 }, "8 of 10", 0.8, "warning"],
  ["exhausted", { limit: 4, used: 4 }, "4 of 4", 1, "danger"],
  ["over a lowered limit", { limit: 4, used: 6 }, "6 of 4", 1, "danger"],
])("%s limit", (_, use, text, filled, tone) => {
  expect(limitView(use)).toEqual({ text, filled, tone });
});

const monthly: MonthlyLimit = {
  ...golden.monthly_limits[0]!,
  name: "eng",
  resets_at: new Date(2027, 0, 1).getTime(),
};
const ENDS = "The month ends Jan 1, 2027, 00:00.";

const REFUSED = "Requests that count toward it are refused until Jan 1, 2027, 00:00.";

// The amounts do not fit the states: colour, icon and words follow the state alone.
test.each([
  ["ok", "neutral", null],
  [
    "warning",
    "warning",
    [TriangleAlert, "warning level reached", (text: string) => `has reached its warning level: ${text} used. ${ENDS}`],
  ],
  ["used_up", "danger", [OctagonAlert, "used up", () => `is used up. ${REFUSED}`]],
] as const)("a monthly limit of each kind in state %s is %s", (state, tone, mark) => {
  for (const [kind, what, used, limit, filled, text] of [
    ["budget", "budget", 1_000_000, 2_000_000, 0.5, "$1 of $2"],
    ["tokens_in", "input token limit", 3_000, 2_000, 1, "3,000 of 2,000 tokens"],
    ["tokens_out", "output token limit", 500, 2_000, 0.25, "500 of 2,000 tokens"],
  ] as const) {
    const view = monthlyView({ ...monthly, state, kind, used, limit });
    expect(view, kind).toMatchObject({ what, tone, filled, text });
    expect(view.alert, kind).toEqual(
      mark && { Icon: mark[0], label: mark[1], notice: `Your monthly ${what} of “eng” ${mark[2](text)}` },
    );
  }
});

// Rounded up, the first would read as used up; the second limit would read as one nobody set.
test.each([
  [49_996_000, 50_000_000, "$49.99 of $50"],
  [1_000_000, 1_005_000, "$1 of $1.005"],
  [103_141_620, 2_000_000_000, "$103.14 of $2000"],
  [999_999, 1_005_000, "$0.999999 of $1.005"],
])("a budget of %i used of %i micro-USD reads %s", (used, limit, text) => {
  expect(monthlyView({ ...monthly, kind: "budget", used, limit }).text).toBe(text);
});

test.each([
  ["policy", false, null, "Your"],
  ["policy", true, "group", "Your group's"],
  ["assignment", true, "organization", "Your organization's"],
] as const)("a limit of a %s, shared %s, is held by %s", (source, shared, holder, owner) => {
  const view = monthlyView({ ...monthly, source, shared });
  expect(view.holder).toBe(holder);
  expect(view.alert?.notice.startsWith(`${owner} monthly budget`)).toBe(true);
});
