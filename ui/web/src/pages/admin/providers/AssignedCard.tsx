import type { AssignedProvider } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatDateTime } from "@gatekeeper/shared/format";
import { formatUsd } from "@gatekeeper/shared/money";

import { AlertTag, Meter } from "../../../limits/Meter";
import { INK, type LimitView, type MonthlyView, limitView, monthlyView } from "../../../limits/view";
import { PRICE_FIELDS } from "./prices";

type LimitProps = { label: string; view: LimitView & { alert?: MonthlyView["alert"] } };

/** One limit of the whole organization, with how much of it is used. */
function Limit({ label, view: { text, filled, tone, alert } }: LimitProps) {
  return (
    <li className="flex min-w-0 flex-col gap-1.5">
      <span className="text-label text-muted">{label}</span>
      <span className={cn("wrap-anywhere", INK[tone])}>{text}</span>
      {filled !== null && <Meter filled={filled} tone={tone} />}
      {alert && <AlertTag alert={alert} tone={tone} className="self-start" />}
    </li>
  );
}

/** A global provider as an organization sees it. Only the service changes it. */
export function AssignedCard({ provider }: { provider: AssignedProvider }) {
  const { name, assigned, health, rpm, concurrency, monthly, models } = provider;
  const month = monthly[0];
  // Health is that of the assigned models: without one there is nothing that could be healthy.
  const [tone, state] = !assigned
    ? (["warning", "No longer assigned"] as const)
    : !models.some((model) => model.assigned)
      ? (["neutral", "no models"] as const)
      : ([health === "healthy" ? "success" : "danger", health] as const);
  return (
    <Card flush aria-label={`${name}, provided by your service`}>
      <CardHeader
        title={name}
        qualifier={
          <span className="inline-flex flex-wrap items-center gap-1.5">
            Provided by your service
            <Badge look="tag" tone={tone}>
              {state}
            </Badge>
          </span>
        }
      />

      {assigned && (
        <>
          <ul
            aria-label={`Limits of ${name}`}
            className="grid gap-x-8 gap-y-3 px-5 pb-3 sm:grid-cols-2 lg:grid-cols-4"
          >
            <Limit label="Requests in the last minute" view={limitView(rpm)} />
            <Limit label="Running now" view={limitView(concurrency)} />
            {monthly.map((limit) => {
              const view = monthlyView(limit);
              return <Limit key={limit.id} label={`Monthly ${view.what}`} view={view} />;
            })}
          </ul>
          {month && (
            <p className="px-5 pb-3 text-label text-muted">
              Month ends {formatDateTime(month.resets_at)}
            </p>
          )}
        </>
      )}

      {models.length > 0 && (
        <>
          <h3 className="mt-1 mb-2.5 border-t px-5 pt-3 font-semibold">
            Models <span className="text-label font-normal text-muted">USD per 1M tokens</span>
          </h3>
          <Table aria-label={`Models of ${name}, provided by your service`}>
            <TableHeader>
              <TableRow>
                <TableHead>Model</TableHead>
                <TableHead>APIs</TableHead>
                {PRICE_FIELDS.map(([field, label]) => (
                  <TableHead key={field} numeric>
                    {label}
                  </TableHead>
                ))}
              </TableRow>
            </TableHeader>
            <TableBody>
              {models.map((model) => (
                <TableRow key={model.id}>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    <p className="flex flex-wrap items-center gap-x-2 gap-y-1 font-medium">
                      {model.public_name}
                      {model.hidden_by_own && (
                        <Badge look="tag" tone="warning">
                          hidden by your own model
                        </Badge>
                      )}
                      {/* Of a withdrawn provider the header says it once. */}
                      {assigned && !model.assigned && (
                        <Badge look="tag" tone="warning">
                          No longer assigned
                        </Badge>
                      )}
                    </p>
                    <p className="text-label text-muted">{model.display_name}</p>
                  </TableCell>
                  <TableCell className="min-w-28 text-label whitespace-normal">
                    {model.apis.join(", ") || "none"}
                  </TableCell>
                  {PRICE_FIELDS.map(([field]) => {
                    const price = model[field];
                    return (
                      <TableCell key={field} numeric>
                        {price === null ? "not priced" : formatUsd(price)}
                      </TableCell>
                    );
                  })}
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </>
      )}
    </Card>
  );
}
