import { formatCount, formatNanoUsd, formatTokens } from "@gatekeeper/shared/format";
import { Card } from "@gatekeeper/shared/components/card";
import { Page } from "@gatekeeper/shared/components/page";

import { Loaded } from "../../api/Loaded";
import { useMyUsage } from "../../api/me";

const HOUR = 3_600_000;

export function Overview() {
  const to = Math.ceil(Date.now() / HOUR) * HOUR;
  const usage = useMyUsage({ from: to - 24 * HOUR, to, bucket: "hour" });
  return (
    <Page title="Overview">
      <Loaded query={usage}>
        {(buckets) => {
          const total = (value: (bucket: (typeof buckets)[number]) => number) =>
            buckets.reduce((sum, bucket) => sum + value(bucket), 0);
          const figures = [
            { label: "Requests", value: formatCount(total((b) => b.requests)) },
            {
              label: "Tokens",
              value: formatTokens(
                total((b) => b.tok_in + b.tok_cache_read + b.tok_cache_write + b.tok_out),
              ),
            },
            { label: "Cost", value: formatNanoUsd(total((b) => b.cost_nusd)) },
          ];
          return (
            <div className="grid gap-4 sm:grid-cols-3">
              {figures.map(({ label, value }) => (
                <Card key={label}>
                  <h2 className="text-label font-medium text-muted">{label}</h2>
                  <p className="my-1 text-figure font-semibold">{value}</p>
                  <p className="text-label text-muted">last 24 hours</p>
                </Card>
              ))}
            </div>
          );
        }}
      </Loaded>
    </Page>
  );
}
