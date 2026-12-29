import type { Settings, SettingsUpdate } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useAdminGet, useAdminWrite } from "./query";
import type { Base } from "./scope";

export type Periods = Pick<Settings, "audit_retention_days" | "usage_retention_days">;

export const useSettings = () => useAdminGet<Settings>("settings");

/** What the next purge would remove with these periods; saves nothing. */
export const previewSettings = (
  base: Base,
  { audit_retention_days, usage_retention_days }: Periods,
) =>
  api.get<Settings>(
    `${base}settings?${new URLSearchParams({
      audit_retention_days: String(audit_retention_days),
      usage_retention_days: String(usage_retention_days),
    })}`,
  );

export const useSaveSettings = () =>
  useAdminWrite((api, change: SettingsUpdate) => api.put<Settings>("settings", change));
