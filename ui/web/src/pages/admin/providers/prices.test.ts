import type { PriceUpdate } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { expect, test } from "vitest";

import { type Edits, priceChanges } from "./prices";

const draft = (price_in: string, price_cache_read: string, price_cache_write: string, price_out: string) =>
  ({ price_in, price_cache_read, price_cache_write, price_out });
const update = (
  model_id: number,
  price_in: number | null,
  price_cache_read: number | null,
  price_cache_write: number | null,
  price_out: number | null,
): PriceUpdate => ({ model_id, price_in, price_cache_read, price_cache_write, price_out });

test.each<[string, Edits, PriceUpdate[], number]>([
  ["nothing touched", {}, [], 0],
  ["typed back to the stored value", { 1: draft("1.25", "0.125", "", "10.00") }, [], 0],
  ["emptied is null", { 1: draft("1.25", "", "", "10") }, [update(1, 1_250_000, null, null, 10_000_000)], 0],
  ["0 is free, not empty", { 3: draft("0", "", "", "0.000001") }, [update(3, 0, null, null, 1)], 0],
  ["unreadable is held back", { 1: draft("x", "", "", ""), 2: draft("3", "0.3", "3.75", "16") }, [update(2, 3_000_000, 300_000, 3_750_000, 16_000_000)], 1],
])("%s", (name, edits, updates, invalid) => {
  expect(priceChanges(golden.models, edits), name).toStrictEqual({ updates, invalid });
});
