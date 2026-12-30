/**
 * Exact conversion between decimal USD text and integer micro-USD, the unit of prices in
 * the management API. No value passes through a fraction.
 */

const MICRO_DIGITS = 6;

export type ParsedUsd = { micro: number | null } | { error: string };

/** An empty field is `null` (not set), which differs from `0`. */
export function parseUsd(text: string): ParsedUsd {
  const trimmed = text.trim();
  if (trimmed === "") return { micro: null };
  if (trimmed.startsWith("-")) return { error: "Must not be negative" };
  const match = /^(\d*)(?:\.(\d+))?$/.exec(trimmed);
  if (!match) return { error: "Enter an amount such as 2.50" };
  const [, whole = "", fraction = ""] = match;
  if (fraction.length > MICRO_DIGITS) return { error: `At most ${MICRO_DIGITS} decimals` };
  const micro = Number(whole + fraction.padEnd(MICRO_DIGITS, "0"));
  return Number.isSafeInteger(micro) ? { micro } : { error: "Amount is too large" };
}

/** The shortest text that `parseUsd` turns back into the same value. */
export function formatMicroUsd(micro: number | null): string {
  if (micro === null) return "";
  const digits = String(micro).padStart(MICRO_DIGITS + 1, "0");
  const fraction = digits.slice(-MICRO_DIGITS).replace(/0+$/, "");
  const whole = digits.slice(0, -MICRO_DIGITS);
  return fraction === "" ? whole : `${whole}.${fraction}`;
}

/** The exact amount with its sign, such as `$2.5`. */
export const formatUsd = (micro: number): string => `$${formatMicroUsd(micro)}`;
