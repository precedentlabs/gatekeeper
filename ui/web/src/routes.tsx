import { LayoutDashboard, type LucideIcon } from "lucide-react";
import type { RouteObject } from "react-router";

import { Overview } from "./pages/user/Overview";

type NavEntry = { path: string; label: string; icon: LucideIcon };

/** One entry per page, in the order of docs/design.md step 8. Paths are below `/gatekeeper`. */
export const routes: RouteObject[] = [{ path: "/", element: <Overview /> }];

/** Same order as the routes. `admin` entries show only for an admin key. */
export const nav: Record<"user" | "admin", NavEntry[]> = {
  user: [{ path: "/", label: "Overview", icon: LayoutDashboard }],
  admin: [],
};
