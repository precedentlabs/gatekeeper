import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { formatDateTime } from "@gatekeeper/shared/format";

import { Loaded } from "../api/Loaded";
import { useMyBudgets } from "../api/me";
import { Meter } from "./Meter";
import { INK, monthlyView } from "./view";

/** The caller's monthly limits and, on an admin key, the organization's. Nothing without any. */
export function MonthlyLimits() {
  const limits = useMyBudgets();
  // Most callers have none, so no card holds their place while the answer is under way.
  if (!limits.isFetched || limits.data?.length === 0) return null;
  return (
    <Card>
      <CardHeader title="Monthly limits" />
      <Loaded query={limits}>
        {(list) => (
          <ul className="flex flex-col divide-y">
            {list.map((limit) => {
              const { holder, what, text, filled, tone, alert } = monthlyView(limit);
              return (
                <li key={limit.id} className="flex flex-col gap-1.5 py-3 first:pt-0 last:pb-0">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="min-w-0 font-medium wrap-anywhere">{limit.name}</span>
                    <span className="text-muted">{what}</span>
                    {holder && <Badge>{holder}</Badge>}
                    {alert && (
                      <Badge look="tag" tone={tone}>
                        <alert.Icon className="size-3" />
                        {alert.label}
                      </Badge>
                    )}
                    <span className={cn("ml-auto", INK[tone])}>{text}</span>
                  </div>
                  <Meter filled={filled} tone={tone} />
                  <p className="text-label text-muted">Month ends {formatDateTime(limit.resets_at)}</p>
                </li>
              );
            })}
          </ul>
        )}
      </Loaded>
    </Card>
  );
}
