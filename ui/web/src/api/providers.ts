import type {
  Endpoint,
  EndpointCreate,
  EndpointTest,
  EndpointUpdate,
  Provider,
  ProviderInput,
} from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const useProviders = () => useGet<Provider[]>("admin/providers");

export const useCreateProvider = () =>
  useWrite((body: ProviderInput) => api.post<Provider>("admin/providers", body));

export const useUpdateProvider = () =>
  useWrite(({ id, ...body }: ProviderInput & { id: number }) =>
    api.put<Provider>(`admin/providers/${id}`, body),
  );

export const useDeleteProvider = () =>
  useWrite((id: number) => api.delete(`admin/providers/${id}`));

export const useCreateEndpoint = () =>
  useWrite((body: EndpointCreate) => api.post<Endpoint>("admin/endpoints", body));

export const useUpdateEndpoint = () =>
  useWrite(({ id, ...body }: EndpointUpdate & { id: number }) =>
    api.put<Endpoint>(`admin/endpoints/${id}`, body),
  );

export const useDeleteEndpoint = () =>
  useWrite((id: number) => api.delete(`admin/endpoints/${id}`));

export const useTestEndpoint = () =>
  useWrite((id: number) => api.post<EndpointTest>(`admin/endpoints/${id}/test`));

/** Answers with the endpoint and its refreshed `discovered` list. */
export const useDiscoverEndpoint = () =>
  useWrite((id: number) => api.post<Endpoint>(`admin/endpoints/${id}/discover`));
