// @vitest-environment jsdom
import type { Me, MyModel, Policy, UsageBucket } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import type { ReactElement } from "react";
import { createMemoryRouter, matchRoutes, type RouteObject } from "react-router";
import { RouterProvider } from "react-router/dom";
import { afterEach, expect, test, vi } from "vitest";

import { api, API } from "../api/client";
import { respond } from "../api/fixtures";
import * as service from "../api/fixtures/service";
import { queryClient } from "../api/query";
import { adminRoute, nav, routes } from "../routes";
import { Shell } from "../Shell";
import { Usage } from "./admin/Usage";
import { Connect } from "./user/Connect";
import { Models } from "./user/Models";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const open = (page: ReactElement) =>
  render(<QueryClientProvider client={queryClient}>{page}</QueryClientProvider>);

test("an open Models page drops a path that is gone, also one of two of the same policy", async () => {
  vi.useFakeTimers();
  const path = { policy: "Engineering", rpm: null, concurrency: null, open_now: true, opens_at: null };
  const model = (paths: MyModel["paths"]): MyModel[] => [
    { id: 1, public_name: "m", display_name: "M", description: "", provider: "p", paths },
  ];
  const get = vi.spyOn(api, "get");
  get.mockResolvedValue(model([{ ...path, qos: "high" }, { ...path, qos: "low" }]));
  const { container } = open(<Models />);
  const rows = () => [...container.querySelectorAll("tbody tr")].map((row) => row.textContent);
  await act(() => vi.advanceTimersByTimeAsync(100));
  expect(rows()).toEqual([
    "EngineeringUnlimitedUnlimitedOpenHigh",
    "EngineeringUnlimitedUnlimitedOpenLow",
  ]);
  get.mockResolvedValue(model([{ ...path, policy: "Other", qos: "normal" }]));
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(rows()).toEqual(["OtherUnlimitedUnlimitedOpenNormal"]);
});

const token = { provider_id: 1, provider: "openai", has_access: true };

test.each([
  ["one is missing", [{ ...token, set_at: null }], "No model can be used yet. Set the token above."],
  [
    "all are set",
    [{ ...token, set_at: 1_798_455_600_000 }],
    "No policy gives you access to a model yet. Ask an admin.",
  ],
  ["their list cannot be read", null, "No model can be used yet."],
])("without a model the Models page says what would help: %s", async (_, tokens, text) => {
  vi.stubGlobal("fetch", async (url: string) => {
    if (!url.endsWith("tokens")) return Response.json([]);
    if (tokens) return Response.json(tokens);
    return Response.json({ error: { message: "Broken." } }, { status: 400 });
  });
  open(<Models />);
  await screen.findByText(tokens ? "openai" : "Broken.");
  await screen.findByText(text);
  const headings = screen.getAllByRole("heading").map((heading) => heading.textContent);
  expect(headings).toEqual(["Models", "Provider tokens"]);
});

test("Connect offers the agent setup first, and each text is copied in one click", async () => {
  const user = userEvent.setup();
  open(<Connect />);
  const { origin } = window.location;
  const url = `${origin}/gatekeeper/skill.md`;
  const copied = async (name: string) => {
    await user.click(screen.getByRole("button", { name }));
    return navigator.clipboard.readText();
  };
  expect(screen.getAllByRole("heading")[1]?.textContent).toBe("Set up with an AI agent");
  expect(await copied("Copy agent skill URL")).toBe(url);
  expect(await copied("Copy the sentence for your agent")).toBe(
    `Read ${url} and set up GateKeeper in this tool.`,
  );
  expect(await copied("Copy Codex settings")).toContain(`base_url = "${origin}/v1"`);
  expect(await copied("Copy Claude Code settings")).toContain(`"ANTHROPIC_BASE_URL": "${origin}"`);
  expect(await copied("Copy OpenAI SDK settings")).toContain(`OPENAI_BASE_URL=${origin}/v1\n`);
  const view = screen.getByRole("link", { name: "View the text" });
  expect(view.getAttribute("href")).toBe("/gatekeeper/skill.md");
});

test("usage without a name can be chosen like any other row", async () => {
  const bucket = (key: string | null, requests: number): UsageBucket => ({
    ts: new Date().setHours(0, 0, 0, 0),
    key,
    requests,
    tok_in: requests,
    tok_cache_read: 0,
    tok_cache_write: 0,
    tok_out: 0,
    cost_nusd: 0,
    queued_ms: 0,
  });
  vi.spyOn(api, "get").mockResolvedValue([bucket("vllm", 5), bucket(null, 3)]);
  open(<Usage />);
  const requests = () => screen.getAllByRole("heading", { name: "Requests" })[0]!.nextSibling;
  const unknown = await screen.findByRole("button", { name: "Unknown", pressed: false });
  expect(requests()?.textContent).toBe("8");
  fireEvent.click(unknown);
  expect(requests()?.textContent).toBe("3");
  fireEvent.click(screen.getByRole("button", { name: "Unknown", pressed: true }));
  expect(requests()?.textContent).toBe("8");
});

/** Answers from the fixtures, `me` with the given one, and returns what is sent. */
function record(me: Me = golden.me) {
  const sent: { method: string; path: string; body: unknown }[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const path = url.slice(API.length);
    const body: unknown = init.body && JSON.parse(init.body as string);
    sent.push({ method: init.method!, path, body });
    return path === "me" ? Response.json(me) : respond(path, init);
  });
  return sent;
}

/**
 * The admin pages at a tenant admin's base and at that of a service admin in a tenant, opened at
 * `address`.
 */
function openAdmin(address: string) {
  const sent = record();
  const router = createMemoryRouter(
    [
      {
        hydrateFallbackElement: <></>,
        children: [adminRoute("admin/"), adminRoute("service/tenants/:slug/admin/")],
      },
    ],
    { initialEntries: [address] },
  );
  open(<RouterProvider router={router} />);
  return { router, sent };
}

const keys = () => queryClient.getQueryCache().getAll().map(({ queryKey }) => String(queryKey[0]));

/** Once nothing is being read or written any more. */
const settled = () =>
  waitFor(() => {
    screen.getAllByRole("heading");
    expect(screen.queryByText("Loading")).toBeNull();
    expect(queryClient.isFetching() + queryClient.isMutating()).toBe(0);
  });

test("what is typed in one tenant's page is gone in another's, and nothing is sent", async () => {
  const [a, b] = ["service/tenants/a/admin/", "service/tenants/b/admin/"];
  const user = userEvent.setup();
  // The same page at the other mount first: each mount loads it for itself.
  const { router, sent } = openAdmin("/admin/prices");
  const price = () =>
    screen.findByRole<HTMLInputElement>("textbox", { name: "Input price of qwen3-coder" });
  const go = (base: string) => act(() => router.navigate(`/${base}prices`));
  await price();
  // Both tenants' models are cached, so that nothing but the base makes the page start over.
  await go(b!);
  await price();
  await go(a!);
  await user.type(await price(), "0.5");
  await go(b!);
  expect((await price()).value).toBe("");
  expect(sent.filter(({ method }) => method !== "GET")).toEqual([]);
  expect(keys()).toEqual(
    ["admin/", b, a].flatMap((base) => [`${base}models`, `${base}providers`]),
  );
  expect(new Set(sent.map(({ path }) => path))).toEqual(new Set(keys()));

  await user.type(await price(), "1");
  await user.click(screen.getByRole("button", { name: "Save 1 changed" }));
  await waitFor(() => expect(sent).toContainEqual(expect.objectContaining({ method: "PUT", path: `${b}prices` })));
});

const [engineering] = golden.policies as [Policy];

/** What a page does only when it is used: more requests, and a navigation of its own. */
const USES: Record<string, (user: UserEvent) => Promise<unknown>> = {
  users: async (user) => {
    await user.click(screen.getByRole("button", { name: "Keys and invites of bob" }));
    await screen.findByRole("heading", { name: "Provider tokens" });
  },
  settings: async (user) => {
    const days = screen.getByLabelText("Audit log, days");
    await user.clear(days);
    await user.type(days, "30{Enter}");
    await screen.findByRole("alertdialog", { name: "Shorten retention?" });
  },
  policies: async (user) => {
    await user.click(screen.getByRole("button", { name: "New policy" }));
    await user.type(screen.getByLabelText("Name"), "Fresh");
    await user.click(screen.getByRole("button", { name: "Create policy" }));
    await screen.findByRole("heading", { name: "Fresh" });
  },
};

test.each([
  "security",
  "access-review",
  "dashboard",
  "users",
  "groups",
  "providers",
  "prices",
  "policies",
  `policies/${engineering.id}`,
  "policies/gone",
  "usage",
  "settings",
])("%s asks, caches and links below the base it is mounted at", async (page) => {
  const base = "service/tenants/a/admin/";
  const { router, sent } = openAdmin(`/${base}${page}`);
  // A download is a link below the same base under the API. React Flow links to its own site.
  const links: string[] = [];
  const readLinks = () => {
    for (const link of document.querySelectorAll('a[href^="/"]')) {
      links.push(link.getAttribute("href")!.replace(API, "/"));
    }
  };
  await settled();
  readLinks();
  await USES[page]?.(userEvent.setup());
  await settled();
  readLinks();

  expect(sent).not.toEqual([]);
  const asked = [...sent.map(({ path }) => path), ...keys()];
  expect(asked.filter((path) => !path.startsWith(base))).toEqual([]);
  expect(links.filter((link) => !link.startsWith(`/${base}`))).toEqual([]);
  expect(router.state.location.pathname).toContain(`/${base}`);
});

test.each([
  ["/admin/users", true],
  ["/admin/policies/x", true],
  // No page of its own, so the app's "Page not found" shows.
  ["/admin", false],
])("the app serves %s: %s", (address, served) => {
  expect(matchRoutes(routes, address) !== null).toBe(served);
});

/** A copy of the app's route objects, because a router writes into them when it loads a page. */
const unloaded = (list: RouteObject[]): RouteObject[] =>
  list.map((route) => {
    const copy = { ...route, children: route.children && unloaded(route.children) };
    if (typeof copy.lazy === "object") copy.lazy = { ...copy.lazy };
    return copy as RouteObject;
  });

/** The whole app, for a service admin below `/service` and else for a tenant's admin. */
function openApp(address: string) {
  const sent = record(address.startsWith("/service") ? service.me : golden.me);
  // As in the app, an address without a page stays within the shell.
  const children = [...unloaded(routes), { path: "*", element: <h1>Page not found</h1> }];
  const pages = { hydrateFallbackElement: <></>, children };
  const router = createMemoryRouter([{ element: <Shell />, children: [pages] }], {
    initialEntries: [address],
  });
  open(<RouterProvider router={router} />);
  return { router, sent, user: userEvent.setup() };
}

test.each([
  ["providers", "Providers", ["models", "providers"]],
  ["prices", "Prices", ["models", "providers"]],
  ["invoices", "Invoices", ["invoices", "tenants", "usage"]],
  ["users", "Service admins", ["users"]],
  ["security", "Security", ["audit", "settings"]],
  ["settings", "Settings", ["settings"]],
])("service/%s asks for nothing but the service's own", async (page, title, asked) => {
  const { sent } = openApp(`/service/${page}`);
  await screen.findByRole("heading", { level: 1, name: title });
  await settled();
  const paths = new Set(sent.map(({ path }) => path.split("?")[0]!));
  paths.delete("me");
  expect([...paths].sort()).toEqual(asked.map((path) => `service/${path}`));
});

type TenantOnly = {
  where: string;
  page: string;
  /** Gets to where the controls are on an organization's page. */
  reach: (user: UserEvent) => Promise<unknown>;
  controls: () => (HTMLElement | null)[];
};

const click = async (user: UserEvent, name: string | RegExp) =>
  user.click(await screen.findByRole("button", { name }));

const openSheet = async (user: UserEvent) => {
  await click(user, "Keys and invites of bob");
  await screen.findByRole("button", { name: "Delete key alice-laptop" });
};

test.each<TenantOnly>([
  {
    where: "the provider form",
    page: "providers",
    reach: (user) => click(user, "Edit provider openai"),
    controls: () => [
      screen.queryByRole("switch", { name: "Per-user token required" }),
      screen.queryByRole("combobox", { name: "When an endpoint moves to a new host" }),
    ],
  },
  {
    where: "the question before a provider is deleted",
    page: "providers",
    reach: (user) => click(user, "Delete provider openai"),
    controls: () => [screen.queryByText(/policy blocks/)],
  },
  {
    where: "the question before a model is deleted",
    page: "providers",
    reach: (user) => click(user, "Delete model gpt-5"),
    controls: () => [screen.queryByText(/policy blocks/)],
  },
  {
    where: "the user table",
    page: "users",
    reach: () => screen.findByRole("switch", { name: "bob enabled" }),
    controls: () => {
      const table = screen.getByRole("switch", { name: "bob enabled" }).closest("table")!;
      return [within(table).queryByRole("columnheader", { name: "Groups" })];
    },
  },
  {
    where: "the user sheet",
    page: "users",
    reach: openSheet,
    controls: () => [
      screen.queryByRole("group", { name: "Groups" }),
      screen.queryByRole("button", { name: "New invite" }),
      screen.queryByRole("button", { name: "Make admin alice-laptop" }),
      screen.queryByRole("button", { name: "Remove admin from alice-admin" }),
      screen.queryByRole("heading", { name: "Provider tokens" }),
    ],
  },
  {
    where: "the new user form",
    page: "users",
    reach: async (user) => {
      await click(user, /^(Invite people|New service admin)$/);
      // An organization asks first whether it is one person or several.
      const one = screen.queryByRole("button", { name: "One person" });
      if (one) await user.click(one);
    },
    controls: () => [
      screen.queryByRole("group", { name: "Groups" }),
      screen.queryByRole("checkbox", { name: "Make it an admin invite" }),
    ],
  },
  {
    where: "the key form",
    page: "users",
    reach: async (user) => {
      await openSheet(user);
      await click(user, "Paste public key");
    },
    controls: () => [screen.queryByRole("checkbox", { name: "Admin key" })],
  },
  {
    where: "the log's filters",
    page: "security",
    reach: () => screen.findByRole("combobox", { name: "Kind" }),
    controls: () => [screen.queryByRole("combobox", { name: "User" })],
  },
])("$where offers an organization's controls only there", async ({ page, reach, controls }) => {
  const shown = async (base: string) => {
    const { user } = openApp(`/${base}${page}`);
    await reach(user);
    await settled();
    const found = controls().map((control) => control !== null);
    cleanup();
    queryClient.clear();
    return found;
  };
  expect(await shown("admin/")).not.toContain(false);
  expect(await shown("service/")).not.toContain(true);
});

test("a service admin gets only admin invites and admin keys", async () => {
  const { sent, user } = openApp("/service/users");
  await openSheet(user);
  await click(user, "Paste public key");
  await user.type(screen.getByLabelText("Key name"), "desk");
  await user.type(screen.getByLabelText("Public key"), "ssh-mldsa87-p384 AAAA");
  await click(user, "Add key");
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Paste public key" })).toBeNull());
  await click(user, "New admin invite");
  await click(user, "Done");
  await click(user, "Close");

  await click(user, "New service admin");
  await user.type(screen.getByLabelText("Username"), "dora");
  await click(user, "Create user and invite");
  await screen.findByRole("dialog", { name: "Invite for dora" });
  await settled();

  const posts = sent.filter(({ method }) => method === "POST");
  expect(posts.map(({ path, body }) => [path.replace(/\d+/, "N"), body])).toEqual([
    ["service/users/N/keys", { name: "desk", public_key: "ssh-mldsa87-p384 AAAA", is_admin: true }],
    ["service/users/N/invites", { is_admin: true }],
    ["service/users", { username: "dora", display_name: "", group_ids: [], ends_at: null }],
    ["service/users/N/invites", { is_admin: true }],
  ]);
});

test("an opened tenant shows its name, and its pages and links stay in it", async () => {
  const base = "/service/tenants/globex/admin/";
  const { router, user } = openApp(`${base}users`);
  const bar = "You are in Globex as service admin. Changes are in its audit log.";
  await screen.findByText(bar);
  await screen.findByRole("switch", { name: "bob enabled" });
  await settled();

  const pages = screen.getByRole("navigation", { name: "Pages" });
  within(pages).getByRole("list", { name: "Globex" });
  expect(within(pages).getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual(
    nav.admin.map(({ path }) => base + path),
  );
  const outside = screen
    .getAllByRole("link")
    .map((link) => link.getAttribute("href")!)
    .filter((href) => !href.startsWith(base));
  expect(outside).toEqual(["/service/tenants"]);

  await user.click(within(pages).getByRole("link", { name: "Providers" }));
  await screen.findByRole("heading", { level: 1, name: "Providers" });
  expect(router.state.location.pathname).toBe(`${base}providers`);
  expect(screen.getByText(bar)).toBeTruthy();

  await user.click(screen.getByRole("link", { name: "Back to tenants" }));
  await waitFor(() => expect(screen.queryByText(bar)).toBeNull());
  expect(router.state.location.pathname).toBe("/service/tenants");
  expect(within(pages).getByRole("link", { name: "Service admins" })).toBeTruthy();
});

test("a tenant that is not in the list is named by its slug", async () => {
  openApp("/service/tenants/nobody/admin/users");
  await screen.findByText("You are in nobody as service admin. Changes are in its audit log.");
  await settled();
  screen.getByRole("list", { name: "nobody" });
});

test("a changed policy asks before the tenant is left", async () => {
  const address = `/service/tenants/acme/admin/policies/${engineering.id}`;
  const { router, user } = openApp(address);
  await user.type(await screen.findByLabelText("Name"), " changed");
  await user.click(screen.getByRole("link", { name: "Back to tenants" }));
  await screen.findByRole("alertdialog", { name: "Leave without saving?" });
  expect(router.state.location.pathname).toBe(address);
});
