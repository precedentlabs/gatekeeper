/** Prices as typed, and what of them has to be sent. */
import type { Model, PriceFields, PriceUpdate } from "@gatekeeper/shared/api";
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

/** The typed text of the models that were touched, by model id. */
export type Edits = Record<number, PriceDraft>;

/** The models that now differ from the server's, and how many touched ones cannot be read. */
export function priceChanges(models: Model[], edits: Edits) {
  const updates: PriceUpdate[] = [];
  let invalid = 0;
  for (const model of models) {
    const draft = edits[model.id];
    if (!draft) continue;
    const prices = parsePrices(draft);
    if (!prices) invalid++;
    else if (PRICE_FIELDS.some(([field]) => prices[field] !== model[field])) {
      updates.push({ model_id: model.id, ...prices });
    }
  }
  return { updates, invalid };
}
