import type { ProviderToken, TokenCheck, TokenInput } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

// `base` says whose tokens: `me`, or `users/<id>` below the base of an admin page.

export const useTokens = (base: string) => useGet<ProviderToken[]>(`${base}/tokens`);

export const useSetToken = (base: string) =>
  useWrite(({ provider_id, ...body }: TokenInput & { provider_id: number }) =>
    api.put<ProviderToken>(`${base}/tokens/${provider_id}`, body),
  );

export const useRemoveToken = (base: string) =>
  useWrite((providerId: number) => api.delete(`${base}/tokens/${providerId}`));

export const useCheckToken = (base: string) =>
  useWrite((providerId: number) => api.post<TokenCheck>(`${base}/tokens/${providerId}/check`));
