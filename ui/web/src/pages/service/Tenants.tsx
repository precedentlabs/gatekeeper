import type { Tenant } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatCount, formatDate } from "@gatekeeper/shared/format";
import { useState } from "react";
import { Link, Navigate, useParams } from "react-router";

import { Loaded } from "../../api/Loaded";
import { useTenants } from "../../api/tenants";
import { StatusBadge, TenantDetail } from "./TenantDetail";
import { TenantDialog } from "./TenantDialog";

function TenantList({ tenants }: { tenants: Tenant[] }) {
  const [creating, setCreating] = useState(false);
  return (
    <Page
      title="Tenants"
      actions={
        <Button variant="primary" onClick={() => setCreating(true)}>
          New tenant
        </Button>
      }
    >
      <Card flush>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Tenant</TableHead>
              <TableHead>Status</TableHead>
              <TableHead numeric>Users</TableHead>
              <TableHead numeric>Connections</TableHead>
              <TableHead>Access ends</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {tenants.map((tenant) => (
              <TableRow key={tenant.id}>
                <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                  <Link
                    to={`/service/tenants/${tenant.slug}`}
                    className="font-medium text-accent hover:underline"
                  >
                    {tenant.name}
                  </Link>
                  <p className="text-label text-muted">{tenant.slug}</p>
                </TableCell>
                <TableCell>
                  <StatusBadge status={tenant.status} />
                </TableCell>
                <TableCell numeric>{tenant.users === null ? "—" : formatCount(tenant.users)}</TableCell>
                <TableCell numeric>{formatCount(tenant.connections)}</TableCell>
                <TableCell>{tenant.ends_at === null ? "—" : formatDate(tenant.ends_at)}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Card>
      {creating && <TenantDialog onClose={() => setCreating(false)} />}
    </Page>
  );
}

/** The list, or at `service/tenants/<slug>` one tenant. */
export function Tenants() {
  const { slug } = useParams();
  // Connections come and go without a write.
  const tenants = useTenants(60_000);
  return (
    <Loaded query={tenants}>
      {(list) => {
        if (!slug) return <TenantList tenants={list} />;
        const tenant = list.find((tenant) => tenant.slug === slug);
        // Deleted, here or by another service admin.
        if (!tenant) return <Navigate to="/service/tenants" replace />;
        return <TenantDetail key={tenant.id} tenant={tenant} />;
      }}
    </Loaded>
  );
}
