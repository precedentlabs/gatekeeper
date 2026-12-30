import type { Group, GroupInput } from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const useGroups = () => useAdminGet<Group[]>("groups");

export const useCreateGroup = () =>
  useAdminWrite((api, body: GroupInput) => api.post<Group>("groups", body));

export const useUpdateGroup = () =>
  useAdminWrite((api, { id, ...body }: Group) => api.put<Group>(`groups/${id}`, body));

export const useDeleteGroup = () => useAdminWrite((api, id: number) => api.delete(`groups/${id}`));
