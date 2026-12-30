/** Display formats. English like the rest of the UI; times are in the browser's time zone. */

const count = new Intl.NumberFormat("en-US");
const compact = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });
/** Nano-USD as dollars, rounded to `decimals` decimals; an amount that has more shows up to `most`. */
export function nanoUsdFormat(decimals: number, most = decimals): (nusd: number) => string {
  const usd = new Intl.NumberFormat("en-US", {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: decimals,
    maximumFractionDigits: most,
  });
  return (nusd) => usd.format(nusd / 1_000_000_000);
}

const usd = nanoUsdFormat(2);
const usdSmall = nanoUsdFormat(4);
const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium" });
const dateTime = new Intl.DateTimeFormat("en-US", {
  dateStyle: "medium",
  timeStyle: "short",
  hourCycle: "h23",
});

/** 12,345 */
export const formatCount = (n: number): string => count.format(n);

/** 1.2M */
export const formatTokens = (n: number): string => compact.format(n);

/** Rounded nano-USD: cents from one dollar up, four decimals below, and a cost is never "$0". */
export function formatNanoUsd(nusd: number): string {
  if (nusd === 0) return usd(0);
  if (nusd < 100_000) return "<$0.0001";
  return (nusd < 1_000_000_000 ? usdSmall : usd)(nusd);
}

/** Dec 28, 2026 */
export const formatDate = (ms: number): string => date.format(ms);

/** Dec 28, 2026, 14:05 */
export const formatDateTime = (ms: number): string => dateTime.format(ms);
