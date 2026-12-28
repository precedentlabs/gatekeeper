import { expect, test } from "vitest";

import { formatNanoUsd } from "./format";

test.each([
  [0, "$0.00"],
  [1, "<$0.0001"],
  [99_999, "<$0.0001"],
  [100_000, "$0.0001"],
  [293_200_000, "$0.2932"],
  [1_000_000_000, "$1.00"],
  [1_234_567_890_000, "$1,234.57"],
])("%d nano-USD shows as %s", (nusd, shown) => {
  expect(formatNanoUsd(nusd)).toBe(shown);
});
