import type { Model, PriceUpdate } from "@gatekeeper/shared/api";

import { useAdminWrite } from "./query";

/** All rows or none; answers with every model. */
export const useSavePrices = () =>
  useAdminWrite((api, rows: PriceUpdate[]) => api.put<Model[]>("prices", rows));
