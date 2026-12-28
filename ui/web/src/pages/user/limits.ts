import type { LimitUse, PathLimits } from "@gatekeeper/shared/api";
import { formatCount, formatDateTime } from "@gatekeeper/shared/format";

/** A limit and its current use. `filled` is the meter's share, `null` without a limit. */
export type LimitView = {
  text: string;
  filled: number | null;
  tone: "neutral" | "warning" | "danger";
};

export function limitView(use: LimitUse | null): LimitView {
  if (!use) return { text: "Unlimited", filled: null, tone: "neutral" };
  const filled = use.used >= use.limit ? 1 : use.used / use.limit;
  return {
    text: `${formatCount(use.used)} of ${formatCount(use.limit)}`,
    filled,
    tone: filled === 1 ? "danger" : filled >= 0.8 ? "warning" : "neutral",
  };
}

export function windowText({ open_now, opens_at }: PathLimits): string {
  if (open_now) return "Open";
  return opens_at === null ? "Closed" : `Closed, opens ${formatDateTime(opens_at)}`;
}
