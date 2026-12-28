import type { PriceListing, PriceUpdate } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const usePrices = () => useGet<PriceListing[]>("admin/prices");

/** All rows or none; answers with the whole list. */
export const useSavePrices = () =>
  useWrite((rows: PriceUpdate[]) => api.put<PriceListing[]>("admin/prices", rows));
