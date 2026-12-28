import type { Group, GroupInput } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const useGroups = () => useGet<Group[]>("admin/groups");

export const useCreateGroup = () =>
  useWrite((body: GroupInput) => api.post<Group>("admin/groups", body));

export const useUpdateGroup = () =>
  useWrite(({ id, ...body }: Group) => api.put<Group>(`admin/groups/${id}`, body));

export const useDeleteGroup = () => useWrite((id: number) => api.delete(`admin/groups/${id}`));
