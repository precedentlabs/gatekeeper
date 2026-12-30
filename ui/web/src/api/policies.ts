import type { Policy, PolicyCreate } from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const usePolicies = () => useAdminGet<Policy[]>("policies");

export const useCreatePolicy = () =>
  useAdminWrite((api, body: PolicyCreate) => api.post<Policy>("policies", body));

/** Answers with the new `version`. */
export const useSavePolicy = () =>
  useAdminWrite((api, policy: Policy) => api.put<Policy>(`policies/${policy.id}`, policy));

export const useDeletePolicy = () => useAdminWrite((api, id: string) => api.delete(`policies/${id}`));
