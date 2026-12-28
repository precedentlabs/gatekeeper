import { formatCount, nanoUsdFormat } from "@gatekeeper/shared/format";

type Format = (value: number) => string;

/** How an axis counts: its smallest step, and one format for all ticks up to `top`. */
export type Unit = { smallest: number; format: (step: number, top: number) => Format };

/** Decimals that show `step` exactly in units of `scale`, a power of ten. */
function decimals(step: number, scale: number): number {
  let digits = 0;
  while ((step * 10 ** digits) % scale !== 0) digits++;
  return digits;
}

const NANO = 1_000_000_000;

export const requestUnit: Unit = { smallest: 1, format: () => formatCount };

export const tokenUnit: Unit = {
  smallest: 1,
  format: (step, top) => {
    const power = Math.min(4, Math.floor(Math.log10(top) / 3));
    const scale = 1000 ** power;
    const digits = decimals(step, scale);
    return (value) => (value / scale).toFixed(digits) + ["", "K", "M", "B", "T"][power];
  },
};

/** Nano-USD, in steps no finer than the four decimals a cost is shown with. */
export const costUnit: Unit = {
  smallest: NANO / 10_000,
  format: (step) => nanoUsdFormat(Math.max(2, decimals(step, NANO))),
};

/** The smallest step of 1, 2, 2.5 or 5 times a power of ten that reaches `max` in four. */
function roundStep(max: number, smallest: number): number {
  for (let power = smallest; ; power *= 10) {
    for (const step of [power, 2 * power, 2.5 * power, 5 * power]) {
      if (step % smallest === 0 && 4 * step >= max) return step;
    }
  }
}

/** Evenly spaced ticks from 0 to at least `max`. */
export function axisTicks(max: number, { smallest, format }: Unit) {
  const step = roundStep(max, smallest);
  const steps = Math.max(1, Math.ceil(max / step));
  const ticks = Array.from({ length: steps + 1 }, (_, i) => i * step);
  return { ticks, format: format(step, steps * step) };
}
