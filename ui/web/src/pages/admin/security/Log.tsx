import type { AuditEvent } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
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
import { formatDateTime } from "@gatekeeper/shared/format";
import { ChevronRight, Download } from "lucide-react";
import { useContext, useState } from "react";
import { useSearchParams } from "react-router";

import { auditDownloadUrl, useAuditLog } from "../../../api/audit";
import { Loaded } from "../../../api/Loaded";
import { ScopeContext, useIsService } from "../../../api/scope";
import { useUsers } from "../../../api/users";
import { escapeText, KINDS, sentence } from "./events";
import { apiParams, type Filters, filterParams, parseFilters, RANGES } from "./filters";
import { LOG_ID } from "./Warnings";

/** Radix allows no empty item value; a filter from the address is trimmed, so it is never this. */
const ANY = " ";

type ChoiceProps = {
  label: string;
  value: string;
  any: string;
  options: [value: string, label: string][];
  onChange: (value: string) => void;
};

function Choice({ label, value, any, options, onChange }: ChoiceProps) {
  return (
    <Field label={label}>
      {(control) => (
        <Select value={value || ANY} onValueChange={(next) => onChange(next === ANY ? "" : next)}>
          <SelectTrigger {...control} className="min-w-36">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ANY}>{any}</SelectItem>
            {options.map(([option, text]) => (
              <SelectItem key={option} value={option}>
                {text}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </Field>
  );
}

function UserChoice({ value, onChange }: Pick<ChoiceProps, "value" | "onChange">) {
  const users = useUsers().data ?? [];
  const options = users.map((user): [string, string] => [String(user.id), user.username]);
  if (value && !options.some(([id]) => id === value)) options.push([value, `user #${value}`]);
  return (
    <Choice label="User" value={value} any="Everyone" options={options} onChange={onChange} />
  );
}

function FilterBar({
  filters,
  onChange,
}: {
  filters: Filters;
  onChange: (changes: Partial<Filters>) => void;
}) {
  // The service's entries name their service admin but carry no user id to filter by.
  const isOfService = useIsService();
  const kinds = Object.entries(KINDS).map(([kind, { label }]): [string, string] => [kind, label]);
  if (filters.kind && !Object.hasOwn(KINDS, filters.kind)) kinds.push([filters.kind, filters.kind]);
  return (
    <div className="flex flex-wrap items-end gap-3 px-5 pb-4">
      <Choice
        label="Time"
        value={filters.range}
        any="Any time"
        options={[
          ...Object.entries(RANGES).map(([range, { label }]): [string, string] => [range, label]),
          ["custom", "Custom dates"],
        ]}
        onChange={(range) => onChange({ range: range as Filters["range"] })}
      />
      {filters.range === "custom" &&
        (["from", "to"] as const).map((end) => (
          <Field key={end} label={end === "from" ? "From day" : "To day"}>
            {(control) => (
              <Input
                {...control}
                type="date"
                value={filters[end]}
                onChange={(event) => onChange({ [end]: event.target.value })}
              />
            )}
          </Field>
        ))}
      <Choice
        label="Kind"
        value={filters.kind}
        any="All kinds"
        options={kinds}
        onChange={(kind) => onChange({ kind })}
      />
      <Choice
        label="Severity"
        value={filters.severity}
        any="All"
        options={[
          ["warning", "Warnings"],
          ["info", "Info"],
        ]}
        onChange={(severity) => onChange({ severity: severity as Filters["severity"] })}
      />
      {!isOfService && <UserChoice value={filters.user} onChange={(user) => onChange({ user })} />}
      <Field label="IP address">
        {(control) => (
          <Input
            {...control}
            // A new key shows the address of a changed URL.
            key={filters.ip}
            defaultValue={filters.ip}
            placeholder="Any"
            className="w-40"
            onBlur={(event) => onChange({ ip: event.target.value.trim() })}
            onKeyDown={(event) => event.key === "Enter" && event.currentTarget.blur()}
          />
        )}
      </Field>
      {filterParams(filters).size > 0 && (
        <Button
          variant="ghost"
          onClick={() =>
            onChange({ range: "", from: "", to: "", kind: "", severity: "", user: "", ip: "" })
          }
        >
          Clear filters
        </Button>
      )}
    </div>
  );
}

function Entry({ event }: { event: AuditEvent }) {
  const [open, setOpen] = useState(false);
  const raw = open ? escapeText(JSON.stringify(event, null, 2)) : "";
  return (
    <>
      <TableRow>
        <TableCell className="align-top">
          <Button
            variant="ghost"
            size="icon"
            aria-expanded={open}
            aria-label={`Details of entry ${event.id}`}
            onClick={() => setOpen(!open)}
          >
            <ChevronRight className={cn("transition-transform", open && "rotate-90")} />
          </Button>
        </TableCell>
        <TableCell className="align-top leading-7 text-muted">{formatDateTime(event.ts)}</TableCell>
        <TableCell className="min-w-72 align-top leading-7 wrap-anywhere whitespace-normal">
          {event.severity === "warning" && (
            <Badge look="tag" tone="warning" className="mr-2">
              Warning
            </Badge>
          )}
          {sentence(event)}
        </TableCell>
        <TableCell className="max-w-40 truncate align-top leading-7">{event.username}</TableCell>
        <TableCell className="align-top leading-7">{event.ip}</TableCell>
      </TableRow>
      {open && (
        <TableRow>
          <TableCell colSpan={5} className="bg-inset">
            <div className="flex items-start gap-2">
              <pre className="min-w-0 flex-1 font-mono text-label wrap-anywhere whitespace-pre-wrap">
                {raw}
              </pre>
              <CopyButton text={raw} label={`Copy entry ${event.id}`} />
            </div>
          </TableCell>
        </TableRow>
      )}
    </>
  );
}

/** The whole log, newest first; its filters live in the page address. */
export function Log() {
  const [searchParams, setSearchParams] = useSearchParams();
  const filters = parseFilters(searchParams);
  const log = useAuditLog(filterParams(filters).toString(), () => apiParams(filters, Date.now()));
  const base = useContext(ScopeContext);
  const downloadUrl = () => auditDownloadUrl(base, apiParams(filters, Date.now()));
  return (
    <Card flush id={LOG_ID}>
      <CardHeader title="Audit log">
        <Button asChild size="small">
          <a
            download
            href={downloadUrl()}
            // A relative range counts from the click, not from when the page was opened.
            onClick={(event) => (event.currentTarget.href = downloadUrl())
            }
          >
            <Download />
            Download JSONL
          </a>
        </Button>
      </CardHeader>
      <FilterBar
        filters={filters}
        onChange={(changes) =>
          setSearchParams(filterParams({ ...filters, ...changes }), { replace: true })
        }
      />
      <Loaded query={log} flush>
        {({ pages }) => {
          const events = pages.flatMap((page) => page.events);
          if (events.length === 0) {
            return <p className="px-5 py-6 text-muted">No entries match these filters.</p>;
          }
          return (
            <div>
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead className="w-10">
                      <span className="sr-only">Details</span>
                    </TableHead>
                    <TableHead>Time</TableHead>
                    <TableHead>Event</TableHead>
                    <TableHead>User</TableHead>
                    <TableHead>IP address</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {events.map((event) => (
                    <Entry key={event.id} event={event} />
                  ))}
                </TableBody>
              </Table>
              {log.hasNextPage && (
                <div className="flex items-center justify-center gap-3 border-t border-hairline-faint py-2">
                  {log.isFetchNextPageError && (
                    <span role="alert" className="text-danger">
                      {log.error?.message}
                    </span>
                  )}
                  <Button
                    variant="ghost"
                    disabled={log.isFetchingNextPage}
                    onClick={() => void log.fetchNextPage()}
                  >
                    Load older entries
                  </Button>
                </div>
              )}
            </div>
          );
        }}
      </Loaded>
    </Card>
  );
}
