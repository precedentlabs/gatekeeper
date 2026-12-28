import type { Settings, SettingsUpdate } from "@gatekeeper/shared/api";

import { api } from "./client";
import { useGet, useWrite } from "./query";

export const useSettings = () => useGet<Settings>("admin/settings");

/** What the next purge would remove with these periods; saves nothing. */
export const previewSettings = ({ audit_retention_days, usage_retention_days }: SettingsUpdate) =>
  api.get<Settings>(
    `admin/settings?${new URLSearchParams({
      audit_retention_days: String(audit_retention_days),
      usage_retention_days: String(usage_retention_days),
    })}`,
  );

export const useSaveSettings = () =>
  useWrite((body: SettingsUpdate) => api.put<Settings>("admin/settings", body));
