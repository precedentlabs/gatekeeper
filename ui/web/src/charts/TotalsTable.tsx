import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatCount, formatNanoUsd, formatTokens } from "@gatekeeper/shared/format";
import type { UsageBucket } from "@gatekeeper/shared/api";

import { nameOf, tokensOf, totalsByKey } from "./series";

type TotalsTableProps = {
  title: string;
  /** What a row is, such as "User". */
  column: string;
  buckets: UsageBucket[];
  /** The chosen row's key; `undefined` for none, because a row's key can be `null`. */
  selected?: UsageBucket["key"];
  /** Makes the names buttons that choose a row. */
  onSelect?: (key: UsageBucket["key"] | undefined) => void;
  /** What a row's key is shown as. */
  label?: (key: UsageBucket["key"]) => string;
  /** Leaves out the average wait, for reports that know no waiting times. */
  noWait?: boolean;
};

export function TotalsTable({
  title,
  column,
  buckets,
  selected,
  onSelect,
  label = nameOf,
  noWait,
}: TotalsTableProps) {
  const rows = totalsByKey(buckets);
  return (
    <Card flush>
      <CardHeader title={title} />
      {rows.length === 0 ? (
        <p className="px-5 py-6 text-center text-muted">No requests in this range.</p>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{column}</TableHead>
              <TableHead numeric>Requests</TableHead>
              <TableHead numeric>Tokens</TableHead>
              <TableHead numeric>Cost</TableHead>
              {!noWait && <TableHead numeric>Average wait</TableHead>}
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((row) => (
              <TableRow key={row.key ?? ""}>
                <TableCell>
                  {onSelect ? (
                    <button
                      type="button"
                      aria-pressed={row.key === selected}
                      className="cursor-pointer font-medium hover:text-accent aria-pressed:text-accent"
                      onClick={() => onSelect(row.key === selected ? undefined : row.key)}
                    >
                      {label(row.key)}
                    </button>
                  ) : (
                    label(row.key)
                  )}
                </TableCell>
                <TableCell numeric>{formatCount(row.requests)}</TableCell>
                <TableCell numeric>{formatTokens(tokensOf(row))}</TableCell>
                <TableCell numeric>{formatNanoUsd(row.cost_nusd)}</TableCell>
                {!noWait && (
                  <TableCell numeric>
                    {(row.queued_ms / row.requests / 1000).toFixed(1)}{" "}
                    <span className="text-muted">s</span>
                  </TableCell>
                )}
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </Card>
  );
}
