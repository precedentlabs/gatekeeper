import type { Policy, PolicyCreate } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const usePolicies = () => useGet<Policy[]>("admin/policies");

export const useCreatePolicy = () =>
  useWrite((body: PolicyCreate) => api.post<Policy>("admin/policies", body));

/** Answers with the new `version`. */
export const useSavePolicy = () =>
  useWrite((policy: Policy) => api.put<Policy>(`admin/policies/${policy.id}`, policy));

export const useDeletePolicy = () => useWrite((id: string) => api.delete(`admin/policies/${id}`));
