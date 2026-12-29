/** The answers to the routes of a service admin's connection. */
import type { Me, ServiceSettings } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";

import * as tenant from "./tenant";

export const me: Me = { ...golden.me, role: "service", organization: null };

const settings: ServiceSettings = structuredClone(golden.service_settings);

/** What the service has in common with a tenant is answered from the tenant's fixtures. */
const shared = (path: string) => path.replace(/^service\//, "admin/");

export function read(path: string, params: URLSearchParams): unknown {
  if (path !== "service/settings") return tenant.read(shared(path), params);
  const { audit_retention_days, audit_next_purge } = settings;
  const days = Number(params.get("audit_retention_days") ?? audit_retention_days);
  return {
    ...settings,
    audit_retention_days: days,
    audit_next_purge: tenant.nextPurge(audit_next_purge, audit_retention_days, days, 23),
  };
}

export function change(method: string, path: string, body: tenant.Body): unknown {
  if (path !== "service/settings") return tenant.change(method, shared(path), body);
  return Object.assign(settings, body);
}
