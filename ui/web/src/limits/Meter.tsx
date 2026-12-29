import { cn } from "@gatekeeper/shared/cn";

import type { LimitView } from "./view";

const FILL = { neutral: "bg-accent", warning: "bg-warning", danger: "bg-danger" };

type MeterProps = { filled: number; tone: LimitView["tone"]; className?: string };

/** The used share of a limit as a bar. It is hidden from screen readers: the amounts stand by it. */
export function Meter({ filled, tone, className }: MeterProps) {
  return (
    <span aria-hidden className={cn("h-1.5 overflow-hidden rounded-bar bg-hairline", className)}>
      <span className={cn("block h-full", FILL[tone])} style={{ width: `${filled * 100}%` }} />
    </span>
  );
}
