import { MutationCache, QueryClient, useMutation, useQuery } from "@tanstack/react-query";
import { useContext } from "react";

import { type ApiError, api } from "./client";
import { type Base, ScopeContext } from "./scope";

declare module "@tanstack/react-query" {
  interface Register {
    defaultError: ApiError;
  }
}

/** Resources refer to each other (a deleted provider takes its models), so a write refreshes all. */
export const queryClient: QueryClient = new QueryClient({
  mutationCache: new MutationCache({ onSuccess: () => queryClient.invalidateQueries() }),
  defaultOptions: {
    // `networkMode`: GateKeeper answers on loopback, whatever the browser thinks of the network.
    queries: {
      networkMode: "always",
      // Before its 503 the tunnel client has already waited up to 30 s for the tunnel.
      retry: (failures, { status }) =>
        failures < 2 && (status === 0 || (status >= 500 && status !== 503)),
    },
    // `gcTime`: a write carries invite texts and API keys, which leave memory with their dialog.
    mutations: { networkMode: "always", gcTime: 0 },
  },
});

export const useGet = <T>(path: string, refetchInterval?: number) =>
  useQuery({
    queryKey: [path],
    queryFn: ({ signal }) => api.get<T>(path, signal),
    refetchInterval,
  });

/** Resolves once the queries on screen show the change. */
export const useWrite = <T, V = void>(write: (input: V) => Promise<T>) =>
  useMutation({ mutationFn: write });

type Api = typeof api;

/** `api` with its paths below `base`. */
const below = (base: Base): Api => ({
  get: <T>(path: string, signal?: AbortSignal) => api.get<T>(base + path, signal),
  post: <T>(path: string, body?: unknown) => api.post<T>(base + path, body),
  put: <T>(path: string, body: unknown) => api.put<T>(base + path, body),
  delete: (path: string) => api.delete(base + path),
});

/** `useGet` of an admin page: request and cache key are the page's base + `path`. */
export const useAdminGet = <T>(path: string, refetchInterval?: number) =>
  useGet<T>(useContext(ScopeContext) + path, refetchInterval);

/** `useWrite` of an admin page: the paths given to `api` are below the page's base. */
export const useAdminWrite = <T, V = void>(write: (api: Api, input: V) => Promise<T>) => {
  const base = useContext(ScopeContext);
  return useWrite((input: V) => write(below(base), input));
};
