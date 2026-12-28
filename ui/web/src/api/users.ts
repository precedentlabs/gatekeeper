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

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const useUsers = () => useGet<User[]>("admin/users");

export const useCreateUser = () =>
  useWrite((body: UserCreate) => api.post<User>("admin/users", body));

export const useUpdateUser = () =>
  useWrite(({ id, ...body }: UserUpdate & { id: number }) =>
    api.put<User>(`admin/users/${id}`, body),
  );

export const useDeleteUser = () => useWrite((id: number) => api.delete(`admin/users/${id}`));

export const useUserKeys = (userId: number) => useGet<UserKey[]>(`admin/users/${userId}/keys`);

export const useCreateUserKey = (userId: number) =>
  useWrite((body: UserKeyCreate) => api.post<UserKey>(`admin/users/${userId}/keys`, body));

export const useUpdateUserKey = (userId: number) =>
  useWrite(({ id, ...body }: UserKeyUpdate & { id: number }) =>
    api.put<UserKey>(`admin/users/${userId}/keys/${id}`, body),
  );

export const useDeleteUserKey = (userId: number) =>
  useWrite((id: number) => api.delete(`admin/users/${userId}/keys/${id}`));

export const useCreateInvite = (userId: number) =>
  useWrite((body: InviteCreate) => api.post<InviteCreated>(`admin/users/${userId}/invites`, body));
