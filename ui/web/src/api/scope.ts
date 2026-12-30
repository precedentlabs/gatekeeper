import { createContext, useContext } from "react";

/**
 * Where an admin page is mounted, the same below `/gatekeeper/api/` and `/gatekeeper/`: a tenant's
 * admin, the service, or the service inside a tenant.
 */
export type Base = "admin/" | "service/" | `service/tenants/${string}/admin/`;

export const ScopeContext = createContext<Base>("admin/");

/** Whether the page is one of the service's own: there are no groups and no user tokens. */
export const useIsService = () => useContext(ScopeContext) === "service/";
