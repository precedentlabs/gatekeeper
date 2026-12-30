import {
  Boxes,
  Building2,
  ChartColumn,
  ChartLine,
  KeyRound,
  LayoutDashboard,
  type LucideIcon,
  Plug,
  Receipt,
  Server,
  Settings as SettingsIcon,
  ShieldAlert,
  Tag,
  UserCheck,
  UserRound,
  UsersRound,
  Workflow,
} from "lucide-react";
import type { ComponentType } from "react";
import { generatePath, Outlet, type RouteObject, useParams } from "react-router";

import { type Base, ScopeContext } from "./api/scope";

type NavEntry = { path: string; label: string; icon: LucideIcon };

/**
 * One entry per page, in the order of docs/design.md step 8. Paths are below `/gatekeeper`. The code
 * of a page loads when it is opened: the charts and the policy editor are most of the app.
 */
export const routes: RouteObject[] = [
  page("/", async () => (await import("./pages/user/Overview")).Overview),
  page("/models", async () => (await import("./pages/user/Models")).Models),
  page("/connect", async () => (await import("./pages/user/Connect")).Connect),
  page("/keys", async () => (await import("./pages/user/Keys")).Keys),
  adminRoute("admin/"),
  {
    element: <Scope pattern="service/" />,
    children: [
      page("service/tenants/:slug?", async () => (await import("./pages/service/Tenants")).Tenants),
      page("service/providers", async () => (await import("./pages/admin/Providers")).Providers),
      page("service/prices", async () => (await import("./pages/admin/Prices")).Prices),
      page("service/invoices", async () => (await import("./pages/service/Invoices")).Invoices),
      page("service/users", async () => (await import("./pages/service/ServiceAdmins")).ServiceAdmins),
      page("service/security", async () => (await import("./pages/admin/Security")).Security),
      page("service/settings", async () => (await import("./pages/admin/Settings")).Settings),
    ],
  },
  {
    lazy: { Component: async () => (await import("./pages/service/Opened")).Opened },
    children: [adminRoute("service/tenants/:slug/admin/")],
  },
];

/**
 * The admin pages at `/` + `pattern`, whose parameters the address fills in. Each call makes its own
 * route objects, because the router writes into them when it loads a page.
 */
export function adminRoute(pattern: Base): RouteObject {
  return {
    element: <Scope pattern={pattern} />,
    // The pattern is on each page: a route with that path would match `/admin` and show no page.
    children: [
      page(`${pattern}security`, async () => (await import("./pages/admin/Security")).Security),
      page(`${pattern}access-review`, async () => (await import("./pages/admin/AccessReview")).AccessReview),
      page(`${pattern}dashboard`, async () => (await import("./pages/admin/Dashboard")).Dashboard),
      page(`${pattern}users`, async () => (await import("./pages/admin/Users")).Users),
      page(`${pattern}groups`, async () => (await import("./pages/admin/Groups")).Groups),
      page(`${pattern}providers`, async () => (await import("./pages/admin/Providers")).Providers),
      page(`${pattern}prices`, async () => (await import("./pages/admin/Prices")).Prices),
      page(`${pattern}policies/:id?`, async () => (await import("./pages/admin/Policies")).Policies),
      page(`${pattern}usage`, async () => (await import("./pages/admin/Usage")).Usage),
      page(`${pattern}settings`, async () => (await import("./pages/admin/Settings")).Settings),
    ],
  };
}

function Scope({ pattern }: { pattern: Base }) {
  const base = `${generatePath(pattern, useParams())}/` as Base;
  // The key: nothing typed in one tenant's page survives into another's.
  return (
    <ScopeContext key={base} value={base}>
      <Outlet />
    </ScopeContext>
  );
}

function page(path: string, load: () => Promise<ComponentType>): RouteObject {
  return { path, lazy: { Component: load } };
}

/**
 * Same order as the routes. `admin` entries show only for an admin key and `service` entries only
 * for a service admin; their paths are below the base of these pages.
 */
export const nav: Record<"user" | "admin" | "service", NavEntry[]> = {
  user: [
    { path: "/", label: "Overview", icon: LayoutDashboard },
    { path: "/models", label: "Models", icon: Boxes },
    { path: "/connect", label: "Connect", icon: Plug },
    { path: "/keys", label: "Keys", icon: KeyRound },
  ],
  admin: [
    { path: "security", label: "Security", icon: ShieldAlert },
    { path: "access-review", label: "Access review", icon: UserCheck },
    { path: "dashboard", label: "Dashboard", icon: ChartColumn },
    { path: "users", label: "Users", icon: UserRound },
    { path: "groups", label: "Groups", icon: UsersRound },
    { path: "providers", label: "Providers", icon: Server },
    { path: "prices", label: "Prices", icon: Tag },
    { path: "policies", label: "Policies", icon: Workflow },
    { path: "usage", label: "Usage", icon: ChartLine },
    { path: "settings", label: "Settings", icon: SettingsIcon },
  ],
  service: [
    { path: "tenants", label: "Tenants", icon: Building2 },
    { path: "providers", label: "Providers", icon: Server },
    { path: "prices", label: "Prices", icon: Tag },
    { path: "invoices", label: "Invoices", icon: Receipt },
    { path: "users", label: "Service admins", icon: UserRound },
    { path: "security", label: "Security", icon: ShieldAlert },
    { path: "settings", label: "Settings", icon: SettingsIcon },
  ],
};
