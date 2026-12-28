import { Card } from "@gatekeeper/shared/components/card";
import { formatCount, formatNanoUsd, formatTokens } from "@gatekeeper/shared/format";

import { sumUsage, type Totals, tokensOf } from "./series";

/** The stat cards of a range: requests, tokens and cost. */
export function UsageFigures({ buckets, range }: { buckets: Totals[]; range: string }) {
  const total = sumUsage(buckets);
  const figures = [
    { label: "Requests", value: formatCount(total.requests) },
    { label: "Tokens", value: formatTokens(tokensOf(total)) },
    { label: "Cost", value: formatNanoUsd(total.cost_nusd) },
  ];
  return (
    <div className="grid gap-4 sm:grid-cols-3">
      {figures.map(({ label, value }) => (
        <Card key={label}>
          <h2 className="text-label font-medium text-muted">{label}</h2>
          <p className="my-1 text-figure font-semibold">{value}</p>
          <p className="text-label text-muted">{range}</p>
        </Card>
      ))}
    </div>
  );
}
