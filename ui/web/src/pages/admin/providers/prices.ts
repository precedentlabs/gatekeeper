/** Prices as typed, and what of them has to be sent. */
import type { PriceFields, PriceListing, PriceUpdate } from "@gatekeeper/shared/api";
import { formatMicroUsd, parseUsd } from "@gatekeeper/shared/money";

export const PRICE_FIELDS: [keyof PriceFields, string][] = [
  ["price_in", "Input"],
  ["price_cache_read", "Cache read"],
  ["price_cache_write", "Cache write"],
  ["price_out", "Output"],
];

export type PriceDraft = Record<keyof PriceFields, string>;

export const EMPTY_DRAFT: PriceDraft = {
  price_in: "",
  price_cache_read: "",
  price_cache_write: "",
  price_out: "",
};

export const draftOf = (prices: PriceFields): PriceDraft => ({
  price_in: formatMicroUsd(prices.price_in),
  price_cache_read: formatMicroUsd(prices.price_cache_read),
  price_cache_write: formatMicroUsd(prices.price_cache_write),
  price_out: formatMicroUsd(prices.price_out),
});

/** `null` when a field is not an amount. */
export function parsePrices(draft: PriceDraft): PriceFields | null {
  const prices = {} as PriceFields;
  for (const [field] of PRICE_FIELDS) {
    const parsed = parseUsd(draft[field]);
    if ("error" in parsed) return null;
    prices[field] = parsed.micro;
  }
  return prices;
}

export const rowKey = (row: { model_id: number; endpoint_id: number }) =>
  `${row.model_id}/${row.endpoint_id}`;

/** The typed text of the rows that were touched, by `rowKey`. */
export type Edits = Record<string, PriceDraft>;

/** The rows that now differ from the server's, and how many touched rows cannot be read. */
export function priceChanges(rows: PriceListing[], edits: Edits) {
  const updates: PriceUpdate[] = [];
  let invalid = 0;
  for (const row of rows) {
    const draft = edits[rowKey(row)];
    if (!draft) continue;
    const prices = parsePrices(draft);
    if (!prices) invalid++;
    else if (PRICE_FIELDS.some(([field]) => prices[field] !== row[field])) {
      updates.push({ model_id: row.model_id, endpoint_id: row.endpoint_id, ...prices });
    }
  }
  return { updates, invalid };
}

/** Gives every endpoint of the model the prices shown in `from`'s row. */
export function copyToSiblings(rows: PriceListing[], edits: Edits, from: PriceListing): Edits {
  const source = edits[rowKey(from)] ?? draftOf(from);
  const next = { ...edits };
  for (const row of rows) {
    if (row.model_id === from.model_id) next[rowKey(row)] = source;
  }
  return next;
}
