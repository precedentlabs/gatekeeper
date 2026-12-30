/** The answers to the routes of a service admin's connection. */
import type {
  Me,
  Provider,
  ServiceSettings,
  Tenant,
  TenantCreate,
  UsageBucket,
  User,
} from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";

import * as tenant from "./tenant";

export const me: Me = { ...golden.me, role: "service", organization: null };

const settings: ServiceSettings = structuredClone(golden.service_settings);
const tenants: Tenant[] = structuredClone(golden.tenants);

/** What the service has in common with a tenant is answered from the tenant's fixtures. */
const shared = (path: string) => path.replace(/^service\//, "admin/");

export function read(path: string, params: URLSearchParams): unknown {
  if (path === "service/tenants") return tenants;
  if (path.endsWith("/assignments")) {
    const slug = path.split("/")[2];
    return golden.assignments.filter((assignment) => assignment.tenant === slug);
  }
  if (path === "service/invoices") return golden.invoices;
  if (path === "service/usage") return usage(params);
  if (path === "service/providers") {
    // The service's providers take no user tokens.
    return (tenant.read(shared(path), params) as Provider[]).map((provider) => ({
      ...provider,
      per_user_token: false,
      tokens_on_new_host: null,
      tokens_missing: [],
    }));
  }
  if (path === "service/users") {
    // The service has no groups. Alice keeps her everyday key, which the server refuses here,
    // because the tests of the key controls need one.
    return (tenant.read(shared(path), params) as User[]).map((user) => ({ ...user, group_ids: [] }));
  }
  if (path !== "service/settings") return tenant.read(shared(path), params);
  const { audit_retention_days, audit_next_purge } = settings;
  const days = Number(params.get("audit_retention_days") ?? audit_retention_days);
  return {
    ...settings,
    audit_retention_days: days,
    audit_next_purge: tenant.nextPurge(audit_next_purge, audit_retention_days, days, 23),
  };
}

/** A tenant's report, with no waits; the tenants stand where it has its first users. */
function usage(params: URLSearchParams) {
  const byTenant = params.get("group_by") === "tenant";
  if (byTenant) params.set("group_by", "user");
  // The ledger answers with the whole of the first day too.
  const from = Number(params.get("from"));
  params.set("from", String(from - (from % 86_400_000)));
  const buckets = (tenant.read("admin/usage", params) as UsageBucket[]).map((bucket) => ({
    ...bucket,
    queued_ms: 0,
  }));
  if (!byTenant) return buckets;
  const slugs = new Map(golden.users.map(({ username }, i) => [username, tenants[i]?.slug]));
  return buckets.flatMap((bucket) => {
    const key = slugs.get(bucket.key!);
    return key ? [{ ...bucket, key }] : [];
  });
}

/** `POST service/tenants`, and `PUT` or `DELETE` below `service/tenants/<slug>`. */
function changeTenant(method: string, path: string, body: tenant.Body): unknown {
  if (method === "POST") {
    const added: Tenant = {
      ...(body as unknown as TenantCreate),
      id: Math.max(...tenants.map(({ id }) => id)) + 1,
      suspended: false,
      created_at: Date.now(),
      status: "active",
      users: 0,
      connections: 0,
      providers: 0,
    };
    tenants.push(added);
    return added;
  }
  const index = tenants.findIndex(({ slug }) => slug === path.split("/")[2]);
  const changed = tenants[index]!;
  if (method === "DELETE") {
    tenants.splice(index, 1);
    return undefined;
  }
  Object.assign(changed, body);
  const ended = changed.ends_at !== null && changed.ends_at <= Date.now();
  changed.status = changed.suspended ? "suspended" : ended ? "ended" : "active";
  return changed;
}

export function change(method: string, path: string, body: tenant.Body): unknown {
  if (path.includes("/assignments/"))
    return method === "DELETE" ? undefined : { ...golden.assignments[0], ...body };
  if (path.startsWith("service/tenants")) return changeTenant(method, path, body);
  if (path !== "service/settings") return tenant.change(method, shared(path), body);
  return Object.assign(settings, body);
}
