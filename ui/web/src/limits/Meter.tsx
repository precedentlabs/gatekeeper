import { Badge } from "@gatekeeper/shared/components/badge";
import { cn } from "@gatekeeper/shared/cn";

import { INK, type LimitView, type MonthlyView } from "./view";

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

type AlertTagProps = {
  alert: NonNullable<MonthlyView["alert"]>;
  tone: LimitView["tone"];
  className?: string;
};

/** Says that a limit has reached its warning level or is used up. */
export function AlertTag({ alert, tone, className }: AlertTagProps) {
  return (
    <Badge look="tag" tone={tone} className={className}>
      <alert.Icon className="size-3" />
      {alert.label}
    </Badge>
  );
}

export type LimitAmountProps = LimitView & { alert?: MonthlyView["alert"] };

/** A limit as a column: how much of it is used, the bar unless there is no limit, and its alert. */
export const LimitAmount = ({ text, filled, tone, alert }: LimitAmountProps) => (
  <>
    <span className={cn("wrap-anywhere", INK[tone])}>{text}</span>
    {filled !== null && <Meter filled={filled} tone={tone} />}
    {alert && <AlertTag alert={alert} tone={tone} className="self-start" />}
  </>
);
