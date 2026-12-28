import type { Model, ModelCreate, ModelUpdate } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const useModels = () => useGet<Model[]>("admin/models");

export const useCreateModel = () =>
  useWrite((body: ModelCreate) => api.post<Model>("admin/models", body));

export const useUpdateModel = () =>
  useWrite(({ id, ...body }: ModelUpdate & { id: number }) =>
    api.put<Model>(`admin/models/${id}`, body),
  );

export const useDeleteModel = () => useWrite((id: number) => api.delete(`admin/models/${id}`));
