import type {
  Assignment,
  AssignmentInput,
  Tenant,
  TenantCreate,
  TenantUpdate,
} from "@gatekeeper/shared/api";
import { useQuery } from "@tanstack/react-query";

import { api } from "./client";
import { useGet, useWrite } from "./query";

const TENANTS = "service/tenants";

/**
 * The slug of a deleted tenant is free again, and what was read below it belongs to nobody then: it
 * is dropped as soon as the tenant is gone from the list, whoever deleted it, and a page that still
 * shows it reads again.
 */
export const useTenants = (refetchInterval?: number) =>
  useQuery({
    queryKey: [TENANTS],
    queryFn: async ({ client, signal }) => {
      const tenants = await api.get<Tenant[]>(TENANTS, signal);
      for (const { id, slug } of client.getQueryData<Tenant[]>([TENANTS]) ?? []) {
        if (tenants.some((tenant) => tenant.id === id)) continue;
        void client.resetQueries({
          predicate: ({ queryKey }) => String(queryKey[0]).startsWith(`${TENANTS}/${slug}/`),
        });
      }
      return tenants;
    },
    refetchInterval,
  });

/** The name of the tenant at `slug`; the slug until the list is there, or if it cannot be read. */
export function useTenantName(slug: string) {
  const tenants = useTenants();
  return tenants.data?.find((tenant) => tenant.slug === slug)?.name ?? slug;
}

export const useCreateTenant = () =>
  useWrite((body: TenantCreate) => api.post<Tenant>("service/tenants", body));

export const useUpdateTenant = (slug: string) =>
  useWrite((body: TenantUpdate) => api.put<Tenant>(`service/tenants/${slug}`, body));

export const useSuspendTenant = (slug: string) =>
  useWrite((suspended: boolean) =>
    api.put<Tenant>(`service/tenants/${slug}/suspended`, { suspended }),
  );

export const useDeleteTenant = (slug: string) =>
  useWrite(() => api.delete(`service/tenants/${slug}`));

export const useAssignments = (slug: string) =>
  useGet<Assignment[]>(`service/tenants/${slug}/assignments`);

/** Assigns the provider or changes its terms. */
export const useAssign = (slug: string) =>
  useWrite(({ provider_id, ...body }: AssignmentInput & { provider_id: number }) =>
    api.put<Assignment>(`service/tenants/${slug}/assignments/${provider_id}`, body),
  );

export const useWithdraw = (slug: string) =>
  useWrite((providerId: number) => api.delete(`service/tenants/${slug}/assignments/${providerId}`));
