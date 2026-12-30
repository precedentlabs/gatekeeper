import type {
  ServiceSettings,
  ServiceSettingsUpdate,
  Settings,
  SettingsUpdate,
} from "@gatekeeper/shared/api";

import { api } from "./client";
import { useAdminGet, useAdminWrite } from "./query";
import type { Base } from "./scope";

/** What is kept for how long. The service has no request records and so no period for them. */
export type Retained = Pick<ServiceSettings, "audit_retention_days" | "audit_next_purge"> &
  Partial<Pick<Settings, "usage_retention_days" | "usage_next_purge">>;

export type Periods = Pick<Retained, "audit_retention_days" | "usage_retention_days">;

export const useSettings = () => useAdminGet<Retained>("settings");

/** For a page of a tenant. */
export const useTenantSettings = () => useAdminGet<Settings>("settings");

/** For a page of the service. */
export const useServiceSettings = () => useAdminGet<ServiceSettings>("settings");

/** What the next purge would remove with these periods; saves nothing. */
export const previewSettings = (
  base: Base,
  { audit_retention_days, usage_retention_days }: Periods,
) => {
  const query = new URLSearchParams({ audit_retention_days: String(audit_retention_days) });
  if (usage_retention_days !== undefined) {
    query.set("usage_retention_days", String(usage_retention_days));
  }
  return api.get<Retained>(`${base}settings?${query}`);
};

export const useSaveSettings = () =>
  useAdminWrite((api, change: SettingsUpdate | ServiceSettingsUpdate) =>
    api.put<unknown>("settings", change),
  );
