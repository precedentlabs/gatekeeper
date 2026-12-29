import type { Model, ModelCreate, ModelUpdate } from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const useModels = () => useAdminGet<Model[]>("models");

export const useCreateModel = () =>
  useAdminWrite((api, body: ModelCreate) => api.post<Model>("models", body));

export const useUpdateModel = () =>
  useAdminWrite((api, { id, ...body }: ModelUpdate & { id: number }) =>
    api.put<Model>(`models/${id}`, body),
  );

export const useDeleteModel = () => useAdminWrite((api, id: number) => api.delete(`models/${id}`));
