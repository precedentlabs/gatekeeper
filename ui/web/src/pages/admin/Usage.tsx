import type { UsageBucket, UsageGroup } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { type Range, useUsage } from "../../api/usage";
import { RangePicker, rangeLabel } from "../../charts/RangePicker";
import { nameOf } from "../../charts/series";
import { TotalsTable } from "../../charts/TotalsTable";
import { UsageCharts } from "../../charts/UsageCharts";
import { UsageFigures } from "../../charts/UsageFigures";

const GROUPS: Record<UsageGroup, string> = { user: "User", model: "Model", provider: "Provider" };

export function Usage() {
  const [range, setRange] = useState<Range>("7d");
  const [group, setGroup] = useState<UsageGroup>("user");
  /** The one row the figures and charts are narrowed to. */
  const [only, setOnly] = useState<UsageBucket["key"]>();
  const usage = useUsage(range, group);

  const actions = (
    <>
      <Select
        value={group}
        onValueChange={(value) => {
          setGroup(value as UsageGroup);
          setOnly(undefined);
        }}
      >
        <SelectTrigger aria-label="Group by">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {Object.entries(GROUPS).map(([value, label]) => (
            <SelectItem key={value} value={value}>
              By {label.toLowerCase()}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <RangePicker value={range} onChange={setRange} />
    </>
  );

  return (
    <Page title="Usage" actions={actions}>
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
                    <span className="text-muted">{GROUPS[group]}</span> {nameOf(only)}
                  </p>
                  <Button size="small" onClick={() => setOnly(undefined)}>
                    Show all
                  </Button>
                </div>
              )}
              <UsageFigures buckets={shown.buckets} range={rangeLabel(range)} />
              <UsageCharts report={shown} />
              <TotalsTable
                title={`By ${group}`}
                column={GROUPS[group]}
                buckets={report.buckets}
                selected={only}
                onSelect={setOnly}
              />
            </>
          );
        }}
      </Loaded>
    </Page>
  );
}
