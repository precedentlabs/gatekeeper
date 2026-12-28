import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { formatCount, formatDate, formatDateTime } from "@gatekeeper/shared/format";
import { ShieldCheck, TriangleAlert } from "lucide-react";
import { Link } from "react-router";

import { useWarnings, WARNING_DAYS, type Warnings as Data } from "../../../api/audit";
import { Loaded } from "../../../api/Loaded";
import { groupWarnings, KINDS, sentence } from "./events";
import { filterParams } from "./filters";

export const LOG_ID = "audit-log";

function AllClear({ from, checkedAt }: { from: number; checkedAt: number }) {
  return (
    <div className="flex items-center gap-4 rounded-lg border border-success/35 bg-success/8 px-4 py-5">
      <ShieldCheck className="size-9 text-success" />
      <div>
        <p className="text-headline font-semibold">No warnings in the last {WARNING_DAYS} days</p>
        <p className="text-muted">
          No refused sign-ins, blocked requests or sensitive changes since {formatDate(from)}.
          Checked {formatDateTime(checkedAt)}.
        </p>
      </div>
    </div>
  );
}

function Groups({ events, truncated, incomplete }: Data) {
  const total = events.reduce((sum, event) => sum + event.count, 0);
  return (
    <>
      <p className="mb-2 flex items-center gap-2 font-semibold text-warning">
        <TriangleAlert className="size-4" />
        {truncated && "At least "}
        {formatCount(total)} {total === 1 ? "warning" : "warnings"}
      </p>
      <ul className="divide-y divide-hairline-faint">
        {groupWarnings(events).map(({ kind, label, count, latest }) => (
          <li key={kind}>
            <Link
              to={{ search: `?${filterParams({ range: "7d", severity: "warning", kind })}` }}
              onClick={() => document.getElementById(LOG_ID)?.scrollIntoView()}
              className="grid grid-cols-[3.5rem_1fr_auto] items-baseline gap-x-3 rounded-md px-1 py-1.5 transition-colors hover:bg-text/3"
            >
              <span className="text-right text-title font-semibold">
                {formatCount(count)}
                {incomplete.includes(kind) && "+"}
              </span>
              <span className="min-w-0">
                <span className="font-medium">{label}</span>
                <span className="block truncate text-label text-muted">{sentence(latest)}</span>
              </span>
              <span className="text-label whitespace-nowrap text-muted max-sm:hidden">
                {formatDateTime(latest.ts)}
              </span>
            </Link>
          </li>
        ))}
      </ul>
    </>
  );
}

/** Answers "is anything wrong this week?": the warnings by kind, or that there are none. */
export function Warnings() {
  const warnings = useWarnings(Object.keys(KINDS));
  return (
    <Card>
      <CardHeader title="Warnings" qualifier={`last ${WARNING_DAYS} days`} />
      <Loaded query={warnings}>
        {(data) =>
          data.events.length === 0 ? (
            <AllClear from={data.from} checkedAt={warnings.dataUpdatedAt} />
          ) : (
            <Groups {...data} />
          )
        }
      </Loaded>
    </Card>
  );
}
