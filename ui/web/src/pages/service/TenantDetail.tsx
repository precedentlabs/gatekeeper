import type { Limit, Tenant, User } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import { toast } from "@gatekeeper/shared/components/toast";
import { formatCount, formatDate, formatDateTime } from "@gatekeeper/shared/format";
import { ArrowLeft } from "lucide-react";
import { useState } from "react";
import { Link } from "react-router";

import { ScopeContext } from "../../api/scope";
import { useDeleteTenant, useSuspendTenant } from "../../api/tenants";
import { Meter } from "../../limits/Meter";
import { INK, limitView } from "../../limits/view";
import { InviteDialog } from "../admin/users/InviteDialog";
import { NewUserDialog } from "../admin/users/NewUserDialog";
import { Assignments, Fact } from "./Assignments";
import { TenantDialog } from "./TenantDialog";

const STATUS = {
  active: { tone: "success", label: "Active", says: null },
  suspended: {
    tone: "warning",
    label: "Suspended",
    says: "Nobody can connect until it is resumed.",
  },
  ended: {
    tone: "warning",
    label: "Ended",
    says: "Its end date has passed. A later one lets it connect again.",
  },
  unavailable: {
    tone: "danger",
    label: "Unavailable",
    says: "Its database cannot be used, so it is not served. The server log says why.",
  },
} as const;

export function StatusBadge({ status }: { status: Tenant["status"] }) {
  const { tone, label } = STATUS[status];
  return (
    <Badge look="tag" tone={tone}>
      {label}
    </Badge>
  );
}

/** A quota and what counts toward it; `null` while that cannot be counted. */
function Quota({ used, limit }: { used: number | null; limit: Limit }) {
  if (used === null) return "—";
  if (limit === "unlimited") return `${formatCount(used)} (no limit)`;
  // Allowing none is a setting of its own, not a limit that is used up.
  if (limit === 0 && used === 0) return "None allowed";
  const { text, filled, tone } = limitView({ used, limit });
  return (
    <>
      <span className={cn(INK[tone])}>{text}</span>
      <Meter filled={filled!} tone={tone} />
    </>
  );
}

function Status({ tenant }: { tenant: Tenant }) {
  const { slug, name, connections, suspended, status, ends_at } = tenant;
  const suspend = useSuspendTenant(slug);
  const { says } = STATUS[status];
  return (
    <Card>
      <CardHeader title="Status">
        {suspended ? (
          <Button
            size="small"
            disabled={suspend.isPending}
            onClick={() => suspend.mutate(false, { onError: (error) => toast.error(error.message) })}
          >
            Resume
          </Button>
        ) : (
          <ConfirmButton
            label="Suspend"
            title={`Suspend ${name}`}
            description={`Nobody can connect until it is resumed. ${
              connections === 0
                ? "It has no open connection."
                : `${formatCount(connections)} open ${connections === 1 ? "connection closes" : "connections close"} at once.`
            } Its data stays.`}
            action="Suspend tenant"
            onConfirm={() => suspend.mutateAsync(true)}
          />
        )}
      </CardHeader>
      <p className="mb-4 flex flex-wrap items-center gap-2">
        <StatusBadge status={status} />
        {says && <span className="text-muted">{says}</span>}
      </p>
      <dl className="grid gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-4">
        <Fact label="Short name">{slug}</Fact>
        <Fact label="Created">{formatDate(tenant.created_at)}</Fact>
        <Fact label="Access ends">{ends_at === null ? "No end" : formatDateTime(ends_at)}</Fact>
        <Fact label="Public addresses only">{tenant.public_only ? "Yes" : "No"}</Fact>
        <Fact label="Users">
          <Quota used={tenant.users} limit={tenant.max_users} />
        </Fact>
        <Fact label="Connections">
          <Quota used={connections} limit={tenant.max_connections} />
        </Fact>
        <Fact label="Own providers">
          <Quota used={tenant.providers} limit={tenant.max_providers} />
        </Fact>
      </dl>
    </Card>
  );
}

function Contact({ tenant }: { tenant: Tenant }) {
  return (
    <Card>
      <CardHeader title="Contact" />
      <dl className="grid gap-x-6 gap-y-3 sm:grid-cols-3">
        <Fact label="Company">{tenant.company || "—"}</Fact>
        <Fact label="Contact person">{tenant.contact || "—"}</Fact>
        <Fact label="Email">{tenant.email || "—"}</Fact>
        <Fact label="Note" className="sm:col-span-3">
          <span className="whitespace-pre-line">{tenant.note || "—"}</span>
        </Fact>
      </dl>
    </Card>
  );
}

/**
 * Creates an admin of the tenant and the invite for their first key, through the tenant's own admin
 * routes: it must be rendered below the tenant's `ScopeContext`.
 */
function InviteAdmin({ tenant }: { tenant: Tenant }) {
  const [creating, setCreating] = useState(false);
  const [invited, setInvited] = useState<User>();
  return (
    <>
      <Button
        size="small"
        disabled={tenant.status === "unavailable"}
        onClick={() => setCreating(true)}
      >
        Invite an admin
      </Button>
      {creating && (
        <NewUserDialog
          title="Invite an admin"
          onCreated={setInvited}
          onClose={() => setCreating(false)}
        />
      )}
      {invited && <InviteDialog user={invited} isAdmin onClose={() => setInvited(undefined)} />}
    </>
  );
}

function Delete({ tenant }: { tenant: Tenant }) {
  const { slug, suspended } = tenant;
  const remove = useDeleteTenant(slug);
  const [typed, setTyped] = useState("");
  return (
    <Card>
      <CardHeader title="Delete tenant" />
      <form
        className="flex flex-col items-start gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          remove.mutate();
        }}
      >
        <p className="max-w-[72ch] text-muted">
          Removes its users, keys, providers, policies and logs for good; the audit log is exported
          first if the export is on. Its name and what it used stay for invoices.
        </p>
        <Field
          label={`Type ${slug} to confirm`}
          help={suspended ? undefined : "Only a suspended tenant can be deleted."}
        >
          {(control) => (
            <Input
              {...control}
              disabled={!suspended}
              autoComplete="off"
              spellCheck={false}
              className="max-w-72"
              value={typed}
              onChange={(event) => setTyped(event.target.value)}
            />
          )}
        </Field>
        {remove.error && (
          <p role="alert" className="text-label text-danger">
            {remove.error.message}
          </p>
        )}
        <Button
          type="submit"
          variant="danger"
          disabled={!suspended || typed !== slug || remove.isPending}
        >
          Delete tenant
        </Button>
      </form>
    </Card>
  );
}

export function TenantDetail({ tenant }: { tenant: Tenant }) {
  const { slug } = tenant;
  const [editing, setEditing] = useState(false);
  return (
    <Page
      title={tenant.name}
      actions={
        <>
          <Button onClick={() => setEditing(true)}>Edit</Button>
          {tenant.status !== "unavailable" && (
            <Button asChild variant="primary">
              <Link to={`/service/tenants/${slug}/admin/security`}>Open</Link>
            </Button>
          )}
        </>
      }
    >
      <Link
        to="/service/tenants"
        className="flex items-center gap-1.5 self-start text-accent hover:underline"
      >
        <ArrowLeft className="size-4" />
        All tenants
      </Link>
      <Status tenant={tenant} />
      <Contact tenant={tenant} />
      <Card>
        <CardHeader title="Admins">
          <ScopeContext value={`service/tenants/${slug}/admin/`}>
            <InviteAdmin tenant={tenant} />
          </ScopeContext>
        </CardHeader>
        <p className="text-muted">
          Invite the first admin here. Open the tenant to manage its users and their keys.
        </p>
      </Card>
      <Assignments slug={slug} />
      <Delete tenant={tenant} />
      {editing && <TenantDialog tenant={tenant} onClose={() => setEditing(false)} />}
    </Page>
  );
}
