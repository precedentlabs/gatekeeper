import { Page } from "@gatekeeper/shared/components/page";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { type Range, useUsage } from "../../api/usage";
import { RangePicker, rangeLabel } from "../../charts/RangePicker";
import { TotalsTable } from "../../charts/TotalsTable";
import { UsageFigures } from "../../charts/UsageFigures";

export function Dashboard() {
  const [range, setRange] = useState<Range>("24h");
  const users = useUsage(range, "user");
  const models = useUsage(range, "model");
  const providers = useUsage(range, "provider");
  return (
    <Page title="Dashboard" actions={<RangePicker value={range} onChange={setRange} />}>
      <Loaded query={users}>
        {({ buckets }) => (
          <>
            <UsageFigures buckets={buckets} range={rangeLabel(range)} />
            <TotalsTable title="By user" column="User" buckets={buckets} />
          </>
        )}
      </Loaded>
      <Loaded query={models}>
        {({ buckets }) => <TotalsTable title="By model" column="Model" buckets={buckets} />}
      </Loaded>
      <Loaded query={providers}>
        {({ buckets }) => <TotalsTable title="By provider" column="Provider" buckets={buckets} />}
      </Loaded>
    </Page>
  );
}
