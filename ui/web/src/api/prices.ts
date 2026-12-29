import type { PriceListing, PriceUpdate } from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const usePrices = () => useAdminGet<PriceListing[]>("prices");

/** All rows or none; answers with the whole list. */
export const useSavePrices = () =>
  useAdminWrite((api, rows: PriceUpdate[]) => api.put<PriceListing[]>("prices", rows));
