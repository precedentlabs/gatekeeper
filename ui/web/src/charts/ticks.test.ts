import { expect, test } from "vitest";

import { axisTicks, costUnit, requestUnit, tokenUnit, type Unit } from "./ticks";

const M = 1_000_000;

test.each<[string, number, Unit, string[]]>([
  ["tokens over a million", 2.6 * M, tokenUnit, ["0M", "1M", "2M", "3M"]],
  ["tokens in half millions", 1.95 * M, tokenUnit, ["0.0M", "0.5M", "1.0M", "1.5M", "2.0M"]],
  ["tokens up to a round top", M, tokenUnit, ["0.00M", "0.25M", "0.50M", "0.75M", "1.00M"]],
  ["tokens at a thousand", 1000, tokenUnit, ["0.00K", "0.25K", "0.50K", "0.75K", "1.00K"]],
  ["few tokens", 90, tokenUnit, ["0", "25", "50", "75", "100"]],
  ["cost around a dollar", 1_700 * M, costUnit, ["$0.00", "$0.50", "$1.00", "$1.50", "$2.00"]],
  ["cost of cents", 90 * M, costUnit, ["$0.000", "$0.025", "$0.050", "$0.075", "$0.100"]],
  ["cost below the shown decimals", 1, costUnit, ["$0.0000", "$0.0001"]],
  ["no cost", 0, costUnit, ["$0.0000", "$0.0001"]],
  ["requests are whole", 9, requestUnit, ["0", "5", "10"]],
  ["many requests", 3500, requestUnit, ["0", "1,000", "2,000", "3,000", "4,000"]],
])("%s: round steps, all with the same decimals", (_, max, unit, labels) => {
  const { ticks, format } = axisTicks(max, unit);
  expect(ticks.map(format)).toEqual(labels);
});
