import type { LimitUnit } from "./LimitField";

/** The limits that a block of a policy and an assignment can set: what each is called and counts. */
export const LIMITS = {
  rpm: { label: "Requests per minute", unit: "count" },
  concurrency: { label: "Running at once", unit: "count" },
  budget: { label: "Budget per month (USD)", unit: "usd" },
  tokens_in: { label: "Input tokens per month", unit: "tokens" },
  tokens_out: { label: "Output tokens per month", unit: "tokens" },
} as const satisfies Record<string, { label: string; unit: LimitUnit }>;

export type LimitName = keyof typeof LIMITS;

export const RATES = ["rpm", "concurrency"] as const satisfies LimitName[];
export const MONTHLY = ["budget", "tokens_in", "tokens_out"] as const satisfies LimitName[];
