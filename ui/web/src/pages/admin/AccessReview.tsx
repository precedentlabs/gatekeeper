import type { AccessKey, AccessModel, AccessUser } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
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
import { formatCount, formatDate, formatDateTime } from "@gatekeeper/shared/format";
import { ChevronRight, Download, Printer } from "lucide-react";
import { useContext, useState } from "react";

import { accessReviewCsvUrl, useAccessReview } from "../../api/audit";
import { Loaded } from "../../api/Loaded";
import { ScopeContext } from "../../api/scope";
import { monthlyLimits } from "../../policy/describe";

/** Paper is light and wide, without the app around the report and without clipped columns. */
const PRINT_STYLE = `@media print {
  @page { size: landscape; margin: 10mm; }
  body { background: white; }
  aside { display: none !important; }
  main { padding: 0 !important; }
  .overflow-x-auto { overflow: visible; }
  th, td { white-space: normal !important; }
}`;

const SHOW: Record<string, { label: string; match: (user: AccessUser) => boolean }> = {
  all: { label: "All users", match: () => true },
  admin: { label: "With an admin key", match: (user) => user.keys.some((key) => key.is_admin) },
  stale: { label: "With an unused key", match: (user) => user.keys.some((key) => key.stale) },
  disabled: { label: "Disabled", match: (user) => !user.enabled },
  token: {
    label: "With a missing token",
    match: (user) => user.models.some((model) => model.token_missing),
  },
};

/** Everything a row and its details say about a user, to search in. */
const words = ({ username, display_name, groups, keys, models }: AccessUser) =>
  [
    username,
    display_name,
    ...groups,
    ...keys.flatMap((key) => [key.name, key.fingerprint]),
    ...models.flatMap((model) => [model.public_name, model.provider, model.policy]),
  ]
    .join("\n")
    .toLowerCase();

function Keys({ keys }: { keys: AccessKey[] }) {
  if (keys.length === 0) return <p className="px-5 py-2 text-muted">No keys.</p>;
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Key</TableHead>
          <TableHead>Fingerprint</TableHead>
          <TableHead>Created</TableHead>
          <TableHead>Last used</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {keys.map((key) => (
          <TableRow key={key.fingerprint}>
            <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
              <span className="mr-2 font-medium">{key.name}</span>
              {key.is_admin && <Badge tone="accent">admin key</Badge>}
              {key.stale && (
                <Badge look="tag" tone="warning" className="ml-1">
                  unused 90 days
                </Badge>
              )}
            </TableCell>
            <TableCell className="max-w-64 truncate font-mono text-label text-muted print:max-w-none print:break-all">
              <span title={key.fingerprint}>{key.fingerprint}</span>
            </TableCell>
            <TableCell>{formatDate(key.created_at)}</TableCell>
            <TableCell>
              {key.last_used_at === null ? "never" : formatDate(key.last_used_at)}
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}

/** The monthly limits of a path, one a line. */
function PerMonth({ model }: { model: AccessModel }) {
  const limits = monthlyLimits(model, (tokens) => `${formatCount(tokens)} tokens`);
  if (limits.length === 0) return "unlimited";
  return limits.map((limit) => (
    <span key={limit} className="block">
      {limit}
    </span>
  ));
}

function Models({ models }: { models: AccessModel[] }) {
  if (models.length === 0) return <p className="px-5 py-2 text-muted">No model access.</p>;
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Model</TableHead>
          <TableHead>Granted by</TableHead>
          <TableHead numeric>Requests/min</TableHead>
          <TableHead numeric>At once</TableHead>
          <TableHead numeric>Per month</TableHead>
          <TableHead>Hours</TableHead>
          <TableHead>Priority class</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {models.map((model) => (
          <TableRow key={`${model.block_id}/${model.public_name}`}>
            <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
              <span className="font-medium">{model.public_name}</span>
              <span className="block text-label text-muted">{model.provider}</span>
              {model.token_missing && (
                <Badge look="tag" tone="warning">
                  token missing
                </Badge>
              )}
            </TableCell>
            <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
              {model.policy} <Badge>{model.via === "user" ? "own block" : "group"}</Badge>
              <span className="block font-mono text-micro text-muted">{model.block_id}</span>
            </TableCell>
            <TableCell numeric>
              {model.rpm === null ? "unlimited" : formatCount(model.rpm)}
            </TableCell>
            <TableCell numeric>
              {model.concurrency === null ? "unlimited" : formatCount(model.concurrency)}
            </TableCell>
            <TableCell numeric>
              <PerMonth model={model} />
            </TableCell>
            <TableCell className="whitespace-normal">{model.windows}</TableCell>
            <TableCell>{model.qos}</TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}

function UserRows({ user }: { user: AccessUser }) {
  const [open, setOpen] = useState(false);
  const admin = user.keys.filter((key) => key.is_admin).length;
  const stale = user.keys.filter((key) => key.stale).length;
  return (
    <>
      <TableRow>
        <TableCell className="print:hidden">
          <Button
            variant="ghost"
            size="icon"
            aria-expanded={open}
            aria-label={`Keys and models of ${user.username}`}
            onClick={() => setOpen(!open)}
          >
            <ChevronRight className={cn("transition-transform", open && "rotate-90")} />
          </Button>
        </TableCell>
        <TableCell className="min-w-32 wrap-anywhere whitespace-normal">
          <span className="font-semibold">{user.username}</span>
          <span className="block text-label text-muted">
            {user.display_name}
          </span>
        </TableCell>
        <TableCell>{user.enabled ? "enabled" : <Badge look="tag">disabled</Badge>}</TableCell>
        <TableCell className="min-w-28 wrap-anywhere whitespace-normal">{user.groups.join(", ") || "none"}</TableCell>
        <TableCell>
          <span className="mr-2">{user.keys.length}</span>
          {admin > 0 && <Badge tone="accent">{admin} admin</Badge>}
          {stale > 0 && (
            <Badge look="tag" tone="warning" className="ml-1">
              {stale} unused
            </Badge>
          )}
        </TableCell>
        <TableCell numeric>{new Set(user.models.map((model) => model.public_name)).size}</TableCell>
        <TableCell>
          {user.last_login === null ? "never" : formatDateTime(user.last_login)}
        </TableCell>
      </TableRow>
      {/* Paper shows every user's details. */}
      <TableRow className={open ? undefined : "hidden print:table-row"}>
        <TableCell colSpan={7} className="bg-inset px-0! py-3">
          <div className="flex flex-col gap-4">
            <Keys keys={user.keys} />
            <Models models={user.models} />
          </div>
        </TableCell>
      </TableRow>
    </>
  );
}

function Report({ users }: { users: AccessUser[] }) {
  const [search, setSearch] = useState("");
  const [show, setShow] = useState("all");
  const needle = search.trim().toLowerCase();
  const shown = users.filter((user) => SHOW[show]!.match(user) && words(user).includes(needle));
  return (
    <>
      <div className="flex flex-wrap items-end gap-3 print:hidden">
        <Field label="Search users, groups, keys, models, policies">
          {(control) => (
            <Input
              {...control}
              type="search"
              className="w-72"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          )}
        </Field>
        <Field label="Show">
          {(control) => (
            <Select value={show} onValueChange={setShow}>
              <SelectTrigger {...control} className="min-w-44">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {Object.entries(SHOW).map(([value, { label }]) => (
                  <SelectItem key={value} value={value}>
                    {label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </Field>
      </div>
      <Card flush>
        {shown.length === users.length ? null : (
          <p className="px-5 pb-3 text-muted">
            Showing {shown.length} of {users.length} users.
          </p>
        )}
        {shown.length === 0 ? (
          <p className="px-5 pb-4 text-muted">No user matches.</p>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead className="w-10 print:hidden">
                  <span className="sr-only">Details</span>
                </TableHead>
                <TableHead>User</TableHead>
                <TableHead>Status</TableHead>
                <TableHead>Groups</TableHead>
                <TableHead>Keys</TableHead>
                <TableHead numeric>Models</TableHead>
                <TableHead>Last login</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {shown.map((user) => (
                <UserRows key={user.user_id} user={user} />
              ))}
            </TableBody>
          </Table>
        )}
      </Card>
    </>
  );
}

export function AccessReview() {
  const review = useAccessReview();
  const base = useContext(ScopeContext);
  return (
    <Page
      title="Access review"
      actions={
        <div className="flex gap-2 print:hidden">
          <Button onClick={() => window.print()}>
            <Printer />
            Print
          </Button>
          <Button asChild>
            <a download href={accessReviewCsvUrl(base)}>
              <Download />
              Download CSV
            </a>
          </Button>
        </div>
      }
    >
      <style>{PRINT_STYLE}</style>
      <Loaded query={review}>
        {(data) => (
          <>
            <p className="text-muted">
              Who can reach which model, and by which policy. As of{" "}
              {formatDateTime(data.generated_at)}.
            </p>
            <Report users={data.users} />
          </>
        )}
      </Loaded>
    </Page>
  );
}
