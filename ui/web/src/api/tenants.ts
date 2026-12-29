import type { Tenant } from "@gatekeeper/shared/api";

import { useGet } from "./query";

export const useTenants = () => useGet<Tenant[]>("service/tenants");

/** The name of the tenant at `slug`; the slug until the list is there, or if it cannot be read. */
export function useTenantName(slug: string) {
  const tenants = useTenants();
  return tenants.data?.find((tenant) => tenant.slug === slug)?.name ?? slug;
}
