import { MutationCache, QueryClient, useMutation, useQuery } from "@tanstack/react-query";

import { type ApiError, api } from "./client";

declare module "@tanstack/react-query" {
  interface Register {
    defaultError: ApiError;
  }
}

/** Resources refer to each other (a renamed model changes prices), so a write refreshes all. */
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
