import type {
  InviteCreate,
  InviteCreated,
  User,
  UserCreate,
  UserKey,
  UserKeyCreate,
  UserKeyUpdate,
  UserUpdate,
} from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const useUsers = () => useAdminGet<User[]>("users");

export const useCreateUser = () =>
  useAdminWrite((api, body: UserCreate) => api.post<User>("users", body));

export const useUpdateUser = () =>
  useAdminWrite((api, { id, ...body }: UserUpdate & { id: number }) =>
    api.put<User>(`users/${id}`, body),
  );

export const useDeleteUser = () => useAdminWrite((api, id: number) => api.delete(`users/${id}`));

export const useUserKeys = (userId: number) => useAdminGet<UserKey[]>(`users/${userId}/keys`);

export const useCreateUserKey = (userId: number) =>
  useAdminWrite((api, body: UserKeyCreate) => api.post<UserKey>(`users/${userId}/keys`, body));

export const useUpdateUserKey = (userId: number) =>
  useAdminWrite((api, { id, ...body }: UserKeyUpdate & { id: number }) =>
    api.put<UserKey>(`users/${userId}/keys/${id}`, body),
  );

export const useDeleteUserKey = (userId: number) =>
  useAdminWrite((api, id: number) => api.delete(`users/${userId}/keys/${id}`));

export const useCreateInvite = (userId: number) =>
  useAdminWrite((api, body: InviteCreate) => api.post<InviteCreated>(`users/${userId}/invites`, body));
