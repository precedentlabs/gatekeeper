import type { InvoiceRow, Tenant } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatCount, nanoUsdFormat } from "@gatekeeper/shared/format";
import { Download } from "lucide-react";
import { useState } from "react";

import { invoicesCsvUrl, useInvoices } from "../../api/invoices";
import { Loaded } from "../../api/Loaded";
import { useTenants } from "../../api/tenants";
import { UsageView } from "../../charts/UsageView";

/** The value of "All tenants": no slug has this character. */
const ALL = "*";
const GROUPS = { tenant: "Tenant", provider: "Provider", model: "Model" };

/** The counted fields of a row, in the order of the columns; the overview shows the first two. */
const COUNTS = [
  ["requests", "Requests"],
  ["estimated", "Of them estimated"],
  ["tok_in", "Input tokens"],
  ["tok_cache_read", "Cache read"],
  ["tok_cache_write", "Cache write"],
  ["tok_out", "Output tokens"],
] as const;
const OVERVIEW = COUNTS.slice(0, 2);

type Sums = Record<(typeof COUNTS)[number][0] | "cost_nusd", number>;

/** A total is rounded to cents; a row shows its nano-USD to the last digit. */
const totalUsd = nanoUsdFormat(2);
const exactUsd = nanoUsdFormat(2, 9);
/** One cent in nano-USD. */
const CENT = 10_000_000;

const monthName = new Intl.DateTimeFormat("en-US", {
  month: "long",
  year: "numeric",
  timeZone: "UTC",
});
/** "December 2026" of `2026-12`. */
const inWords = (month: string) => monthName.format(Date.parse(month));

/**
 * 36 months as `YYYY-MM`, newest first. The first is the one that may still run: months are the
 * server's, whose time zone is not known, so one is over when it is over at UTC-12, the last zone.
 */
function lastMonths(now: number) {
  const latest = new Date(now - 12 * 3_600_000);
  return Array.from({ length: 36 }, (_, back) =>
    new Date(Date.UTC(latest.getUTCFullYear(), latest.getUTCMonth() - back)).toISOString().slice(0, 7),
  );
}

function sum(rows: Sums[]): Sums {
  const total = {
    requests: 0,
    estimated: 0,
    tok_in: 0,
    tok_cache_read: 0,
    tok_cache_write: 0,
    tok_out: 0,
    cost_nusd: 0,
  };
  for (const row of rows) {
    for (const [field] of COUNTS) total[field] += row[field];
    total.cost_nusd += row.cost_nusd;
  }
  return total;
}

const Heads = ({ columns }: { columns: readonly (typeof COUNTS)[number][] }) => (
  <>
    {columns.map(([field, label]) => (
      // Wraps on a phone, so that the overview shows its cost without scrolling.
      <TableHead key={field} numeric className="max-sm:whitespace-normal">
        {label}
      </TableHead>
    ))}
    <TableHead numeric>Cost (USD)</TableHead>
  </>
);

type FiguresProps = {
  columns: readonly (typeof COUNTS)[number][];
  sums: Sums;
  usd: (nusd: number) => string;
};

const Figures = ({ columns, sums, usd }: FiguresProps) => (
  <>
    {columns.map(([field]) => (
      <TableCell key={field} numeric>
        {formatCount(sums[field])}
      </TableCell>
    ))}
    <TableCell numeric>{usd(sums.cost_nusd)}</TableCell>
  </>
);

/** `live`: the tenants there are, once they are known. */
type InvoiceProps = { rows: InvoiceRow[]; month: string; live?: Tenant[] };

/** The totals of every tenant, then what each one used of which model. */
function Invoice({ rows, month, live }: InvoiceProps) {
  // By id: a deleted tenant's slug and name may be those of a later one.
  const tenants = [...Map.groupBy(rows, (row) => row.tenant_id)]
    .map(([id, rows]) => {
      const { name, tenant: slug } = rows[0]!;
      const deleted = live && !live.some((tenant) => tenant.id === id);
      const total = sum(rows);
      // In whole cents, so that the sum of all is that of the amounts shown.
      total.cost_nusd = Math.round(total.cost_nusd / CENT) * CENT;
      return { id, name, about: deleted ? `${slug} · deleted` : slug, rows, total };
    })
    .sort((a, b) => a.name.localeCompare(b.name));
  return (
    <>
      <Card flush>
        <CardHeader title={`Totals for ${month}`} />
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Tenant</TableHead>
              <Heads columns={OVERVIEW} />
            </TableRow>
          </TableHeader>
          <TableBody>
            {tenants.map(({ id, name, about, total }) => (
              <TableRow key={id}>
                <TableCell className="min-w-24 wrap-anywhere whitespace-normal">
                  {name}
                  <p className="text-label text-muted">{about}</p>
                </TableCell>
                <Figures columns={OVERVIEW} sums={total} usd={totalUsd} />
              </TableRow>
            ))}
            {tenants.length > 1 && (
              <TableRow className="font-semibold">
                <TableCell>Total</TableCell>
                <Figures
                  columns={OVERVIEW}
                  sums={sum(tenants.map(({ total }) => total))}
                  usd={totalUsd}
                />
              </TableRow>
            )}
          </TableBody>
        </Table>
      </Card>
      {tenants.map(({ id, name, about, rows, total }) => (
        <Card key={id} flush>
          <CardHeader title={name} qualifier={`${about} · ${month}`} />
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Provider</TableHead>
                <TableHead>Model</TableHead>
                <Heads columns={COUNTS} />
              </TableRow>
            </TableHeader>
            <TableBody>
              {rows.map((row) => (
                <TableRow key={JSON.stringify([row.provider, row.model])}>
                  <TableCell>{row.provider}</TableCell>
                  <TableCell>{row.model}</TableCell>
                  <Figures columns={COUNTS} sums={row} usd={exactUsd} />
                </TableRow>
              ))}
              <TableRow className="font-semibold">
                <TableCell colSpan={2}>Total</TableCell>
                <Figures columns={COUNTS} sums={total} usd={totalUsd} />
              </TableRow>
            </TableBody>
          </Table>
        </Card>
      ))}
    </>
  );
}

export function Invoices() {
  const months = lastMonths(Date.now());
  // The last complete month: the one invoices are written for.
  const [month, setMonth] = useState(months[1]!);
  const [chosen, setChosen] = useState<{ slug: string; name: string }>();
  const invoices = useInvoices(month);
  const live = useTenants();

  // A deleted tenant is only in the rows; the chosen one stays in a month without rows of it.
  const names = new Map(chosen ? [[chosen.slug, chosen.name]] : []);
  for (const row of invoices.data ?? []) names.set(row.tenant, row.name);
  for (const { slug, name } of live.data ?? []) names.set(slug, name);
  /** The names by slug, each with its slug where another tenant has the same name. */
  const labels = new Map(
    [...Map.groupBy(names, ([, name]) => name)].flatMap(([name, same]) =>
      same.map(([slug]) => [slug, same.length > 1 ? `${name} (${slug})` : name] as const),
    ),
  );

  const actions = (
    <>
      <Select value={month} onValueChange={setMonth}>
        <SelectTrigger aria-label="Month">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {months.map((value) => (
            <SelectItem key={value} value={value}>
              {inWords(value)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Select
        value={chosen?.slug ?? ALL}
        onValueChange={(slug) =>
          setChosen(slug === ALL ? undefined : { slug, name: names.get(slug)! })
        }
      >
        <SelectTrigger aria-label="Tenant">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={ALL}>All tenants</SelectItem>
          {[...labels]
            .sort(([, a], [, b]) => a.localeCompare(b))
            .map(([slug, label]) => (
              <SelectItem key={slug} value={slug}>
                {label}
              </SelectItem>
            ))}
        </SelectContent>
      </Select>
      <Button asChild>
        <a download href={invoicesCsvUrl(month, chosen?.slug)}>
          <Download />
          Download CSV
        </a>
      </Button>
    </>
  );

  return (
    <Page title="Invoices" actions={actions}>
      <p className="max-w-prose text-muted">
        All amounts are in US dollars (USD), for the service’s models only: what a tenant’s own
        providers cost is not included. “Of them estimated” counts the requests that ended without
        token counts from the provider, so their tokens and cost are estimated from the length of the
        text. In the CSV file, <code className="font-mono">cost_nusd</code> is in billionths of a US
        dollar: divide by 1,000,000,000.
      </p>
      {month === months[0] && (
        <p role="status">
          {inWords(month)} may not be over yet, so these amounts may still grow.
        </p>
      )}
      <Loaded query={invoices}>
        {(all) => {
          const rows = chosen ? all.filter((row) => row.tenant === chosen.slug) : all;
          if (rows.length > 0) {
            return <Invoice rows={rows} month={inWords(month)} live={live.data} />;
          }
          return (
            <Card>
              <p className="py-8 text-center text-muted">
                No usage of the service’s models{chosen && ` by ${chosen.name}`} in {inWords(month)}.
              </p>
            </Card>
          );
        }}
      </Loaded>
      <UsageView groups={GROUPS} ledger tenantNames={labels}>
        {(choices, report) => (
          <section aria-labelledby="usage-over-time" className="mt-3 flex flex-col gap-5">
            <header className="flex flex-wrap items-center gap-3">
              <h2 id="usage-over-time" className="text-title font-semibold">
                Usage over time
              </h2>
              <div className="ml-auto flex flex-wrap items-center gap-2">{choices}</div>
            </header>
            {report}
          </section>
        )}
      </UsageView>
    </Page>
  );
}
