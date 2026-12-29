import {
  Boxes,
  ChartColumn,
  ChartLine,
  KeyRound,
  LayoutDashboard,
  type LucideIcon,
  Plug,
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
import type { RouteObject } from "react-router";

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
  page("/admin/security", async () => (await import("./pages/admin/Security")).Security),
  page("/admin/access-review", async () => (await import("./pages/admin/AccessReview")).AccessReview),
  page("/admin/dashboard", async () => (await import("./pages/admin/Dashboard")).Dashboard),
  page("/admin/users", async () => (await import("./pages/admin/Users")).Users),
  page("/admin/groups", async () => (await import("./pages/admin/Groups")).Groups),
  page("/admin/providers", async () => (await import("./pages/admin/Providers")).Providers),
  page("/admin/prices", async () => (await import("./pages/admin/Prices")).Prices),
  page("/admin/policies/:id?", async () => (await import("./pages/admin/Policies")).Policies),
  page("/admin/usage", async () => (await import("./pages/admin/Usage")).Usage),
  page("/admin/settings", async () => (await import("./pages/admin/Settings")).Settings),
];

function page(path: string, load: () => Promise<ComponentType>): RouteObject {
  return { path, lazy: { Component: load } };
}

/** Same order as the routes. `admin` entries show only for an admin key. */
export const nav: Record<"user" | "admin", NavEntry[]> = {
  user: [
    { path: "/", label: "Overview", icon: LayoutDashboard },
    { path: "/models", label: "Models", icon: Boxes },
    { path: "/connect", label: "Connect", icon: Plug },
    { path: "/keys", label: "Keys", icon: KeyRound },
  ],
  admin: [
    { path: "/admin/security", label: "Security", icon: ShieldAlert },
    { path: "/admin/access-review", label: "Access review", icon: UserCheck },
    { path: "/admin/dashboard", label: "Dashboard", icon: ChartColumn },
    { path: "/admin/users", label: "Users", icon: UserRound },
    { path: "/admin/groups", label: "Groups", icon: UsersRound },
    { path: "/admin/providers", label: "Providers", icon: Server },
    { path: "/admin/prices", label: "Prices", icon: Tag },
    { path: "/admin/policies", label: "Policies", icon: Workflow },
    { path: "/admin/usage", label: "Usage", icon: ChartLine },
    { path: "/admin/settings", label: "Settings", icon: SettingsIcon },
  ],
};
