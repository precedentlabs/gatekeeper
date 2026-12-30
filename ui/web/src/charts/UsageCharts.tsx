import {
  formatCount,
  formatDateTime,
  formatNanoUsd,
  formatTokens,
} from "@gatekeeper/shared/format";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import {
  Bar,
  BarChart,
  CartesianGrid,
  Rectangle,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

import type { UsageReport } from "../api/usage";
import { fillSeries, followsServerDays, type Slot, type Totals } from "./series";
import { axisTicks, costUnit, requestUnit, tokenUnit, type Unit } from "./ticks";

type Series = { label: string; field: keyof Totals; color: string };

/** The fixed order and colours of the token kinds. */
const TOKENS: Series[] = [
  { label: "Input", field: "tok_in", color: "var(--kind-input)" },
  { label: "Output", field: "tok_out", color: "var(--kind-output)" },
  { label: "Cache read", field: "tok_cache_read", color: "var(--kind-cache-read)" },
  { label: "Cache write", field: "tok_cache_write", color: "var(--kind-cache-write)" },
];
const COST: Series[] = [{ label: "Cost", field: "cost_nusd", color: "var(--accent)" }];
const REQUESTS: Series[] = [{ label: "Requests", field: "requests", color: "var(--accent)" }];

const hourTick = new Intl.DateTimeFormat("en-US", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const dayTick = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  timeZone: "UTC",
});
const dayTitle = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "UTC" });

/**
 * A day starts at the server's midnight. This much later, UTC has the server's date for every
 * server from UTC-10 to UTC+13, whatever the browser's time zone.
 */
const INTO_DAY = 13 * 3_600_000;

type ChartProps = {
  title: string;
  slots: Slot[];
  bucket: UsageReport["bucket"];
  series: Series[];
  format: (value: number) => string;
  unit: Unit;
};

function Chart({ title, slots, bucket, series, format, unit }: ChartProps) {
  const axis = { tick: { fill: "var(--muted)", fontSize: 11 }, tickLine: false } as const;
  const highest = slots.reduce(
    (max, slot) => Math.max(max, series.reduce((sum, { field }) => sum + slot[field], 0)),
    0,
  );
  const y = axisTicks(highest, unit);
  return (
    <Card>
      <CardHeader title={title} qualifier={`per ${bucket}`}>
        {series.length > 1 && (
          <ul className="flex flex-wrap gap-3 text-label text-muted">
            {series.map(({ label, color }) => (
              <li key={label} className="flex items-center gap-1.5">
                <span className="size-2 rounded-swatch" style={{ background: color }} />
                {label}
              </li>
            ))}
          </ul>
        )}
      </CardHeader>
      <ResponsiveContainer width="100%" height={220}>
        <BarChart data={slots} margin={{ top: 4, right: 0, bottom: 0, left: 0 }}>
          <CartesianGrid vertical={false} stroke="var(--hairline)" />
          <XAxis
            {...axis}
            dataKey="ts"
            tickFormatter={(ts: number) =>
              bucket === "day" ? dayTick.format(ts + INTO_DAY) : hourTick.format(ts)
            }
            axisLine={{ stroke: "var(--hairline)" }}
            minTickGap={16}
          />
          <YAxis
            {...axis}
            ticks={y.ticks}
            domain={[0, y.ticks.at(-1)!]}
            tickFormatter={y.format}
            axisLine={false}
            width="auto"
          />
          <Tooltip
            isAnimationActive={false}
            cursor={{ fill: "var(--text)", fillOpacity: 0.05 }}
            content={({ active, payload }) => {
              const slot = payload?.[0]?.payload as Slot | undefined;
              if (!active || !slot) return null;
              return (
                <div className="rounded-lg border border-hairline-strong bg-overlay px-2.5 py-2 text-label">
                  <p className="font-medium">
                    {bucket === "day"
                      ? dayTitle.format(slot.ts + INTO_DAY)
                      : formatDateTime(slot.ts)}
                    {slot.running && (
                      <span className="font-normal text-muted"> (in progress)</span>
                    )}
                  </p>
                  {series.map(({ label, field, color }) => (
                    <p key={label} className="flex items-center gap-1.5">
                      <span className="size-2 rounded-swatch" style={{ background: color }} />
                      <span className="text-muted">{label}</span>
                      <span className="ml-auto pl-3">{format(slot[field])}</span>
                    </p>
                  ))}
                </div>
              );
            }}
          />
          {series.map(({ label, field, color }) => (
            <Bar
              key={field}
              name={label}
              dataKey={field}
              stackId="stack"
              fill={color}
              isAnimationActive={false}
              shape={(bar) => (
                <Rectangle {...bar} fillOpacity={(bar.payload as Slot).running ? 0.45 : 1} />
              )}
            />
          ))}
        </BarChart>
      </ResponsiveContainer>
    </Card>
  );
}

type UsageChartsProps = {
  report: UsageReport;
  /** The server counts in its own days, so none of them is cut off by the range. */
  wholeDays?: boolean;
};

/** Tokens, cost and requests over the report's range, or what will appear there. */
export function UsageCharts({ report, wholeDays }: UsageChartsProps) {
  if (report.buckets.length === 0) {
    return (
      <Card>
        <p className="py-8 text-center text-muted">
          No requests in this range. Usage appears here when a request finishes.
        </p>
      </Card>
    );
  }
  const slots = fillSeries(report);
  const notes = [
    slots.some((slot) => slot.running) && "A lighter bar is still in progress.",
    followsServerDays(report) &&
      (wholeDays
        ? "Days follow the server's time zone."
        : "Days follow the server's time zone, so the first and last bar may cover only part of a day."),
  ].filter(Boolean);
  const shared = { slots, bucket: report.bucket };
  return (
    <>
      <Chart {...shared} title="Tokens" series={TOKENS} format={formatTokens} unit={tokenUnit} />
      <div className="grid gap-4 lg:grid-cols-2">
        <Chart {...shared} title="Cost" series={COST} format={formatNanoUsd} unit={costUnit} />
        <Chart
          {...shared}
          title="Requests"
          series={REQUESTS}
          format={formatCount}
          unit={requestUnit}
        />
      </div>
      {notes.length > 0 && <p className="text-label text-muted">{notes.join(" ")}</p>}
    </>
  );
}
