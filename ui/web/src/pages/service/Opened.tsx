import { ArrowLeft } from "lucide-react";
import { Link, Outlet, useParams } from "react-router";

import { useTenantName } from "../../api/tenants";

/** Around the admin pages of a tenant that a service admin has opened. */
export function Opened() {
  const name = useTenantName(useParams().slug!);
  return (
    <div className="flex flex-col gap-5">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 rounded-lg border border-warning/35 bg-warning/8 px-4 py-2.5">
        <p className="min-w-0 font-medium wrap-anywhere">
          You are in {name} as service admin. Changes are in its audit log.
        </p>
        <Link
          to="/service/tenants"
          className="ml-auto flex items-center gap-1.5 text-accent hover:underline print:hidden"
        >
          <ArrowLeft className="size-4" />
          Back to tenants
        </Link>
      </div>
      <Outlet />
    </div>
  );
}
