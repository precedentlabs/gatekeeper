import type { PathLimits } from "@gatekeeper/shared/api";
import { formatDateTime } from "@gatekeeper/shared/format";

export function windowText({ open_now, opens_at }: PathLimits): string {
  if (open_now) return "Open";
  return opens_at === null ? "Closed" : `Closed, opens ${formatDateTime(opens_at)}`;
}
