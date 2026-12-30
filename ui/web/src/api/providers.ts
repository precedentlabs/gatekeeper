import type {
  Endpoint,
  EndpointCreate,
  EndpointTest,
  EndpointUpdate,
  Provider,
  ProviderInput,
} from "@gatekeeper/shared/api";

import { useAdminGet, useAdminWrite } from "./query";

export const useProviders = () => useAdminGet<Provider[]>("providers");

export const useCreateProvider = () =>
  useAdminWrite((api, body: ProviderInput) => api.post<Provider>("providers", body));

export const useUpdateProvider = () =>
  useAdminWrite((api, { id, ...body }: ProviderInput & { id: number }) =>
    api.put<Provider>(`providers/${id}`, body),
  );

export const useDeleteProvider = () =>
  useAdminWrite((api, id: number) => api.delete(`providers/${id}`));

export const useCreateEndpoint = () =>
  useAdminWrite((api, body: EndpointCreate) => api.post<Endpoint>("endpoints", body));

export const useUpdateEndpoint = () =>
  useAdminWrite((api, { id, ...body }: EndpointUpdate & { id: number }) =>
    api.put<Endpoint>(`endpoints/${id}`, body),
  );

export const useDeleteEndpoint = () =>
  useAdminWrite((api, id: number) => api.delete(`endpoints/${id}`));

export const useTestEndpoint = () =>
  useAdminWrite((api, id: number) => api.post<EndpointTest>(`endpoints/${id}/test`));

/** Answers with the endpoint and its refreshed `discovered` list. */
export const useDiscoverEndpoint = () =>
  useAdminWrite((api, id: number) => api.post<Endpoint>(`endpoints/${id}/discover`));
