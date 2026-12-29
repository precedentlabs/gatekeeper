import { createContext } from "react";

/**
 * Where an admin page is mounted, the same below `/gatekeeper/api/` and `/gatekeeper/`: a tenant's
 * admin, the service, or the service inside a tenant.
 */
export type Base = "admin/" | "service/" | `service/tenants/${string}/admin/`;

export const ScopeContext = createContext<Base>("admin/");
