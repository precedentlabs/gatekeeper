import type { UsageBucket } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { type ReactNode, useState } from "react";

import { Loaded } from "../api/Loaded";
import { useIsService } from "../api/scope";
import { type Range, type ReportGroup, useUsage } from "../api/usage";
import { RangePicker, rangeLabel } from "./RangePicker";
import { nameOf } from "./series";
import { TotalsTable } from "./TotalsTable";
import { UsageCharts } from "./UsageCharts";
import { UsageFigures } from "./UsageFigures";

type UsageViewProps<G extends ReportGroup> = {
  /** The groupings to choose from by their names; the first is chosen at the start. */
  groups: Record<G, string>;
  /** What to call the tenants, by slug; a key that is not in it shows as it is. */
  tenantNames?: ReadonlyMap<string, string>;
  /** Places the choices and the report. */
  children: (choices: ReactNode, report: ReactNode) => ReactNode;
};

/** The usage of the page's scope over a range, split by one of `groups`. */
export function UsageView<G extends ReportGroup>({
  groups,
  tenantNames,
  children,
}: UsageViewProps<G>) {
  const [range, setRange] = useState<Range>("7d");
  const [group, setGroup] = useState(() => Object.keys(groups)[0] as G);
  /** The one row the figures and charts are narrowed to. */
  const [only, setOnly] = useState<UsageBucket["key"]>();
  const usage = useUsage(range, group);
  /** The service's report comes from its ledger: whole days, and no waiting times. */
  const ledger = useIsService();
  const labelOf = (key: UsageBucket["key"]) =>
    (group === "tenant" && key !== null && tenantNames?.get(key)) || nameOf(key);

  const choices = (
    <>
      <Select
        value={group}
        onValueChange={(value) => {
          setGroup(value as G);
          setOnly(undefined);
        }}
      >
        <SelectTrigger aria-label="Group by">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {Object.entries<string>(groups).map(([value, label]) => (
            <SelectItem key={value} value={value}>
              By {label.toLowerCase()}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <RangePicker value={range} onChange={setRange} daysOnly={ledger} />
    </>
  );

  return children(
    choices,
    <Loaded query={usage}>
      {(report) => {
        const shown =
          only === undefined
            ? report
            : { ...report, buckets: report.buckets.filter((bucket) => bucket.key === only) };
        return (
          <>
            {only !== undefined && (
              <div className="flex items-center gap-3">
                <p>
                  <span className="text-muted">{groups[group]}</span> {labelOf(only)}
                </p>
                <Button size="small" onClick={() => setOnly(undefined)}>
                  Show all
                </Button>
              </div>
            )}
            <UsageFigures buckets={shown.buckets} range={rangeLabel(range)} />
            <UsageCharts report={shown} wholeDays={ledger} />
            <TotalsTable
              title={`By ${group}`}
              column={groups[group]}
              buckets={report.buckets}
              selected={only}
              onSelect={setOnly}
              label={labelOf}
              noWait={ledger}
            />
          </>
        );
      }}
    </Loaded>,
  );
}
