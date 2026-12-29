// @vitest-environment jsdom
import type { Me } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { createMemoryRouter, MemoryRouter } from "react-router";
import { RouterProvider } from "react-router/dom";
import { afterEach, expect, test, vi } from "vitest";

import { API } from "./api/client";
import * as service from "./api/fixtures/service";
import { queryClient } from "./api/query";
import { Shell, Sidebar } from "./Shell";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const user: Me = { ...golden.me, role: "user" };

test.each<[string, Me | undefined, string[], string | null]>([
  ["a user", user, ["/"], null],
  ["an admin", golden.me, ["/", "/admin/users"], "admin key"],
  ["a service admin", service.me, ["/service/settings"], "service admin"],
  ["not answered yet", undefined, [], null],
])("%s sees only the pages of the role", (_, me, shown, badge) => {
  const html = renderToStaticMarkup(
    <MemoryRouter>
      <Sidebar me={me} />
    </MemoryRouter>,
  );
  const pages = ["/", "/admin/users", "/service/settings"];
  expect(pages.filter((page) => html.includes(`href="${page}"`))).toEqual(shown);
  expect(["admin key", "service admin"].filter((text) => html.includes(`>${text}<`))).toEqual(
    badge ? [badge] : [],
  );
});

test.each<[string, string, Me]>([
  ["/", "/service/tenants", service.me],
  ["/admin/users", "/service/tenants", service.me],
  ["/services", "/service/tenants", service.me],
  ["/service/settings", "/service/settings", service.me],
  ["/admin/users", "/admin/users", golden.me],
  ["/", "/", user],
])("%s leads to %s for the role of %o", async (address, end, me) => {
  const asked: string[] = [];
  vi.stubGlobal("fetch", async (url: string) => {
    asked.push(url.slice(API.length));
    return Response.json(url === `${API}me` ? me : []);
  });
  const seen: string[] = [];
  function Page() {
    seen.push(router.state.location.pathname);
    return <h1>A page</h1>;
  }
  const router = createMemoryRouter(
    [{ element: <Shell />, children: [{ path: "*", element: <Page /> }] }],
    { initialEntries: [address] },
  );
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await screen.findByRole("heading", { name: "A page" });
  // The page before the redirect is never shown.
  expect(new Set(seen)).toEqual(new Set([end]));
  // A service admin has no such route.
  expect(asked.includes("me/budgets")).toBe(me.role !== "service");
});
