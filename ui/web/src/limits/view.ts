import type { LimitUse, MonthlyLimit } from "@gatekeeper/shared/api";
import { formatCount, formatDateTime } from "@gatekeeper/shared/format";
import { formatUsd } from "@gatekeeper/shared/money";
import { type LucideIcon, OctagonAlert, TriangleAlert } from "lucide-react";

/** A limit and its current use. `filled` is the meter's share, `null` without a limit. */
export type LimitView = {
  text: string;
  filled: number | null;
  tone: "neutral" | "warning" | "danger";
};

/** The text colour that goes with a tone. */
export const INK = { neutral: "", warning: "text-warning", danger: "text-danger" };

/** A lowered limit can be passed, and the meter is full then. */
const share = ({ used, limit }: LimitUse) => (used >= limit ? 1 : used / limit);

export function limitView(use: LimitUse | null): LimitView {
  if (!use) return { text: "Unlimited", filled: null, tone: "neutral" };
  const filled = share(use);
  return {
    text: `${formatCount(use.used)} of ${formatCount(use.limit)}`,
    filled,
    tone: filled === 1 ? "danger" : filled >= 0.8 ? "warning" : "neutral",
  };
}

/** What a monthly limit of a kind is called in a sentence. */
export const MONTHLY_KINDS: Record<MonthlyLimit["kind"], string> = {
  budget: "budget",
  tokens_in: "input token limit",
  tokens_out: "output token limit",
};

/** From $1 on a used amount drops the part of a cent: rounded up, it could read as the whole limit. */
const usedUsd = (micro: number) => formatUsd(micro < 1_000_000 ? micro : micro - (micro % 10_000));

/** How a monthly limit's amounts read, `used` apart from the limit: micro-USD for a budget, else tokens. */
export const monthlyAmounts = (kind: unknown) =>
  kind === "budget"
    ? { format: formatUsd, used: usedUsd, unit: "" }
    : { format: formatCount, used: formatCount, unit: " tokens" };

/** How a state looks and what it says. The server decides the state: nothing here judges amounts. */
export const STATES = {
  ok: { tone: "neutral", alert: null },
  warning: {
    tone: "warning",
    alert: { Icon: TriangleAlert, label: "warning level reached", says: "has reached its warning level" },
  },
  used_up: { tone: "danger", alert: { Icon: OctagonAlert, label: "used up", says: "is used up" } },
} as const;

export type MonthlyView = LimitView & {
  filled: number;
  what: string;
  /** Who shares the limit with the caller, if anyone. */
  holder: "organization" | "group" | null;
  /** `null` while the state is `ok`. `notice` is the sentence of the banner. */
  alert: { Icon: LucideIcon; label: string; notice: string } | null;
};

export function monthlyView(monthly: MonthlyLimit): MonthlyView {
  const { source, name, kind, shared, resets_at, state } = monthly;
  const { tone, alert } = STATES[state];
  const what = MONTHLY_KINDS[kind];
  const holder = source === "assignment" ? "organization" : shared ? "group" : null;
  const { format, used, unit } = monthlyAmounts(kind);
  const text = `${used(monthly.used)} of ${format(monthly.limit)}${unit}`;
  return {
    text,
    filled: share(monthly),
    tone,
    what,
    holder,
    alert: alert && {
      Icon: alert.Icon,
      label: alert.label,
      notice:
        `${holder ? `Your ${holder}'s` : "Your"} monthly ${what} of “${name}” ${alert.says}` +
        (state === "used_up"
          ? `. Requests that count toward it are refused until ${formatDateTime(resets_at)}.`
          : `: ${text} used. The month ends ${formatDateTime(resets_at)}.`),
    },
  };
}
