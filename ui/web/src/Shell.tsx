import type { Me } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { cn } from "@gatekeeper/shared/cn";
import { NavLink, Outlet, useNavigation } from "react-router";

import { Loaded } from "./api/Loaded";
import { useMe } from "./api/me";
import type { Base } from "./api/scope";
import { nav } from "./routes";

type NavListProps = {
  label: string;
  entries: (typeof nav)["user"];
  /** Where the paths of `entries` start, for those of the admin pages. */
  base?: Base;
};

function NavList({ label, entries, base }: NavListProps) {
  return (
    <ul aria-label={label} className="flex flex-col gap-0.5 max-md:flex-row">
      {entries.map(({ path, label, icon: Icon }) => (
        <li key={path}>
          <NavLink
            to={base ? `/${base}${path}` : path}
            className={({ isActive, isPending }) =>
              cn(
                "flex items-center gap-2.5 rounded-md px-2.5 py-2 font-medium whitespace-nowrap text-muted transition-colors",
                isActive ? "bg-surface text-text [&_svg]:text-accent" : "hover:bg-text/3 hover:text-text",
                isPending && "bg-text/5 text-text",
              )
            }
          >
            <Icon className="size-4" />
            {label}
          </NavLink>
        </li>
      ))}
    </ul>
  );
}

/** `me` is missing until the server has answered. */
export function Sidebar({ me }: { me: Me | undefined }) {
  return (
    <aside className="sticky top-0 flex h-dvh w-56 shrink-0 flex-col gap-4 overflow-y-auto border-r bg-sidebar px-3 py-5 max-md:static max-md:h-auto max-md:w-full max-md:flex-row max-md:flex-wrap max-md:items-center max-md:gap-x-3 max-md:gap-y-2 max-md:border-r-0 max-md:border-b max-md:px-4 max-md:py-3">
      <div className="px-2.5 max-md:px-0">
        <p className="text-title font-semibold">GateKeeper</p>
        <p className="truncate text-label text-muted max-md:hidden">{globalThis.location?.host}</p>
      </div>
      <nav
        aria-label="Pages"
        className="flex flex-1 flex-col gap-4 max-md:order-last max-md:basis-full max-md:flex-row max-md:gap-1 max-md:overflow-x-auto"
      >
        <NavList label="Your account" entries={nav.user} />
        {me?.is_admin_key && (
          <div>
            <p className="px-2.5 pb-1.5 text-micro font-semibold text-muted max-md:hidden">Admin</p>
            <NavList label="Admin" entries={nav.admin} base="admin/" />
          </div>
        )}
      </nav>
      {me && (
        <div className="flex items-center gap-2 border-t px-2.5 pt-4 max-md:ml-auto max-md:border-t-0 max-md:p-0">
          <div className="min-w-0">
            <p className="truncate font-medium">{me.display_name || me.username}</p>
            <p className="truncate text-label text-muted max-md:hidden">{me.username}</p>
          </div>
          {me.is_admin_key && <Badge className="ml-auto">admin key</Badge>}
        </div>
      )}
    </aside>
  );
}

export function Shell() {
  const me = useMe();
  // The code of a page loads when it is opened; until then the page before stays.
  const isOpening = useNavigation().state === "loading";
  return (
    <div className="flex min-h-dvh max-md:flex-col">
      <Sidebar me={me.data} />
      <main
        aria-busy={isOpening}
        className="min-w-0 flex-1 px-9 pt-6 pb-16 max-xl:px-6 max-md:px-4 max-md:pt-4.5"
      >
        {isOpening && (
          <span role="status" className="sr-only">
            Loading
          </span>
        )}
        {/* The delay keeps a page that opens at once from flickering. */}
        <div
          // What is typed now would be lost with the page, after its question about unsaved changes.
          inert={isOpening}
          className={cn(
            "max-w-[1560px] transition-opacity",
            isOpening && "opacity-45 delay-150",
          )}
        >
          <Loaded query={me}>{() => <Outlet />}</Loaded>
        </div>
      </main>
    </div>
  );
}
