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
import type { RouteObject } from "react-router";

import { AccessReview } from "./pages/admin/AccessReview";
import { Dashboard } from "./pages/admin/Dashboard";
import { Groups } from "./pages/admin/Groups";
import { Policies } from "./pages/admin/Policies";
import { Prices } from "./pages/admin/Prices";
import { Providers } from "./pages/admin/Providers";
import { Security } from "./pages/admin/Security";
import { Settings } from "./pages/admin/Settings";
import { Usage } from "./pages/admin/Usage";
import { Users } from "./pages/admin/Users";
import { Connect } from "./pages/user/Connect";
import { Keys } from "./pages/user/Keys";
import { Models } from "./pages/user/Models";
import { Overview } from "./pages/user/Overview";

type NavEntry = { path: string; label: string; icon: LucideIcon };

/** One entry per page, in the order of docs/design.md step 8. Paths are below `/gatekeeper`. */
export const routes: RouteObject[] = [
  { path: "/", element: <Overview /> },
  { path: "/models", element: <Models /> },
  { path: "/connect", element: <Connect /> },
  { path: "/keys", element: <Keys /> },
  { path: "/admin/security", element: <Security /> },
  { path: "/admin/access-review", element: <AccessReview /> },
  { path: "/admin/dashboard", element: <Dashboard /> },
  { path: "/admin/users", element: <Users /> },
  { path: "/admin/groups", element: <Groups /> },
  { path: "/admin/providers", element: <Providers /> },
  { path: "/admin/prices", element: <Prices /> },
  { path: "/admin/policies/:id?", element: <Policies /> },
  { path: "/admin/usage", element: <Usage /> },
  { path: "/admin/settings", element: <Settings /> },
];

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
