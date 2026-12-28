import { expect, test } from "vitest";

import { formatMicroUsd, parseUsd } from "./money";

test.each([
  ["0.000001", 1, "0.000001"],
  ["0", 0, "0"],
  ["15", 15_000_000, "15"],
  ["", null, ""],
  ["  ", null, ""],
  ["2.50", 2_500_000, "2.5"],
  [".5", 500_000, "0.5"],
  ["0.1", 100_000, "0.1"],
  ["4.35", 4_350_000, "4.35"],
  ["9007199254.740991", Number.MAX_SAFE_INTEGER, "9007199254.740991"],
])("%j is %j micro-USD and shows as %j", (text, micro, shown) => {
  expect(parseUsd(text)).toEqual({ micro });
  expect(formatMicroUsd(micro)).toBe(shown);
});

test.each([
  ["0.0000001", "At most 6 decimals"],
  ["-1", "Must not be negative"],
  ["9007199254.740992", "Amount is too large"],
  ["1,5", "Enter an amount such as 2.50"],
  ["1e3", "Enter an amount such as 2.50"],
  ["5.", "Enter an amount such as 2.50"],
  [".", "Enter an amount such as 2.50"],
])("%j is rejected: %s", (text, error) => {
  expect(parseUsd(text)).toEqual({ error });
});
