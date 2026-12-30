import { Page } from "@gatekeeper/shared/components/page";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useMyUsage } from "../../api/me";
import type { Range } from "../../api/usage";
import { RangePicker, rangeLabel } from "../../charts/RangePicker";
import { UsageCharts } from "../../charts/UsageCharts";
import { UsageFigures } from "../../charts/UsageFigures";
import { MonthlyLimits } from "../../limits/MonthlyLimits";

export function Overview() {
  const [range, setRange] = useState<Range>("24h");
  const usage = useMyUsage(range);
  return (
    <Page title="Overview" actions={<RangePicker value={range} onChange={setRange} />}>
      <MonthlyLimits />
      <Loaded query={usage}>
        {(report) => (
          <>
            <UsageFigures buckets={report.buckets} range={rangeLabel(range)} />
            <UsageCharts report={report} />
          </>
        )}
      </Loaded>
    </Page>
  );
}
