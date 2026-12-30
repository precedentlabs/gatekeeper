// @vitest-environment jsdom
import type {
  Assignment,
  AssignmentInput,
  Model,
  Tenant,
  TenantCreate,
  TenantUpdate,
  User,
} from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { Toaster } from "@gatekeeper/shared/components/toast";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { createMemoryRouter, Outlet } from "react-router";
import { RouterProvider } from "react-router/dom";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { API } from "../../api/client";
import { queryClient } from "../../api/query";
import { ScopeContext } from "../../api/scope";
import { Users } from "../admin/Users";
import { Opened } from "./Opened";
import { Tenants } from "./Tenants";

// Stubbed before the date formats are made.
vi.hoisted(() => vi.stubEnv("TZ", "UTC"));

type Sent = { method: string; path: string; body?: unknown };

let sent: Sent[] = [];
let tenants: Tenant[] = [];
let assignments: Assignment[] = [];
let models: Model[] = [];
/** Those of an opened tenant. */
let users: User[] = [];
/** Per method and path, what its answer waits for. */
let held: Record<string, Promise<unknown>> = {};
/** With it, every write is refused. */
let refusal: string | undefined;

beforeEach(() => {
  sent = [];
  tenants = structuredClone(golden.tenants);
  assignments = structuredClone(golden.assignments);
  models = structuredClone(golden.models);
  users = golden.users;
  held = {};
  refusal = undefined;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const path = url.slice(API.length);
    const method = init.method!;
    await held[`${method} ${path}`];
    if (method === "GET") {
      if (path === "service/tenants") return Response.json(tenants);
      if (path.endsWith("/assignments")) {
        const [, , slug] = path.split("/");
        if (!tenants.some((tenant) => tenant.slug === slug)) {
          return Response.json({ error: { message: "Not found." } }, { status: 404 });
        }
        return Response.json(assignments.filter((a) => a.tenant === slug));
      }
      if (path.endsWith("/admin/users")) return Response.json(users);
      if (path.endsWith("/admin/groups")) return Response.json(golden.groups);
      if (path.endsWith("/admin/seat-invites")) return Response.json([]);
      return Response.json(path === "service/providers" ? golden.providers : models);
    }
    const body = init.body ? (JSON.parse(init.body as string) as object) : undefined;
    sent.push({ method, path, body });
    if (refusal) return Response.json({ error: { message: refusal } }, { status: 409 });
    return write(method, path.split("/"), body);
  });
});

/** As the server would, as far as the pages can tell. `parts` are those of the path. */
function write(method: string, parts: string[], body: object | undefined): Response {
  const [, , slug, what, id] = parts;
  if (what === "admin") {
    return Response.json(parts.at(-1) === "invites" ? golden.invite_created : { id: 7, ...body });
  }
  if (what === "assignments") {
    const index = assignments.findIndex((a) => a.tenant === slug && a.provider_id === Number(id));
    const old = assignments[index];
    if (method === "DELETE") {
      assignments.splice(index, 1);
      return new Response(null, { status: 204 });
    }
    const provider = golden.providers.find((p) => p.id === Number(id))!.name;
    const stored = {
      ...(body as AssignmentInput),
      tenant: slug!,
      provider_id: Number(id),
      provider,
      monthly: old?.monthly ?? [],
    };
    if (old) assignments[index] = stored;
    else assignments.push(stored);
    return Response.json(stored);
  }
  if (method === "DELETE") {
    tenants = tenants.filter((tenant) => tenant.slug !== slug);
    return new Response(null, { status: 204 });
  }
  if (method === "POST") {
    const counted = { users: 0, connections: 0, providers: 0, suspended: false, created_at: 0 };
    const added = { ...(body as TenantCreate), ...counted, id: 9, status: "active" as const };
    tenants.push(added);
    return Response.json(added);
  }
  const index = tenants.findIndex((tenant) => tenant.slug === slug);
  tenants[index] = { ...tenants[index]!, ...body };
  return Response.json(tenants[index]);
}

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function open(path: string) {
  const router = createMemoryRouter(
    [
      {
        element: (
          <ScopeContext value="service/">
            <Outlet />
          </ScopeContext>
        ),
        children: [{ path: "service/tenants/:slug?", element: <Tenants /> }],
      },
      {
        element: <Opened />,
        children: [
          {
            path: "service/tenants/:slug/admin/users",
            element: (
              <ScopeContext value="service/tenants/acme/admin/">
                <Users />
              </ScopeContext>
            ),
          },
        ],
      },
    ],
    { initialEntries: [path] },
  );
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
      <Toaster />
    </QueryClientProvider>,
  );
  return router;
}

/** Another service admin changed something, and it is loaded again. */
async function reload() {
  await act(async () => {
    await queryClient.refetchQueries();
    // The queries tell the page in a timer of their own.
    const { promise, resolve } = Promise.withResolvers<void>();
    setTimeout(resolve);
    await promise;
  });
}

const type = (label: string, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });

async function pick(user: UserEvent, label: string, option: string) {
  await user.click(screen.getByRole("combobox", { name: label }));
  await user.click(screen.getByRole("option", { name: option }));
}

const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });

/** The terms of a golden tenant, as a form sends them. */
function termsOf(slug: string): TenantUpdate {
  const { id, slug: _, suspended, created_at, status, users, connections, providers, ...terms } =
    golden.tenants.find((tenant) => tenant.slug === slug)!;
  return terms;
}

test("the list shows a dash for what cannot be counted", async () => {
  tenants = [{ ...tenants[0]!, status: "unavailable", users: null, connections: 0, providers: null }];
  open("/service/tenants");
  const row = (await screen.findByRole("link", { name: "ACME" })).closest("tr")!;
  const cells = within(row).getAllByRole("cell").map((cell) => cell.textContent);
  expect(cells).toEqual(["ACMEacme", "Unavailable", "—", "0", "—"]);
});

test("a new tenant sends exactly what was entered and its page opens", async () => {
  const user = userEvent.setup();
  const router = open("/service/tenants");
  await user.click(await screen.findByRole("button", { name: "New tenant" }));
  const slug = screen.getByLabelText<HTMLInputElement>("Short name");

  type("Name", " Müller & Sons, Ltd. ");
  expect(slug.value).toBe("m-ller-sons-ltd");
  type("Name", `${"a".repeat(31)} b`);
  expect(slug.value).toBe("a".repeat(31));
  type("Short name", "muller");
  type("Name", "Müller");
  // Once typed, it no longer follows the name.
  expect(slug.value).toBe("muller");

  type("Company", "Müller GmbH");
  type("Contact person", "Eva Müller");
  type("Email", "eva@muller.example");
  type("Note", "first line\nsecond line");
  type("Access ends", "2027-06-15");
  await pick(user, "Users at most", "Value");
  await pick(user, "Own providers at most", "Value");
  type("Own providers at most, value", "0");
  await user.click(button("Create tenant"));

  await waitFor(() => expect(router.state.location.pathname).toBe("/service/tenants/muller"));
  expect(sent).toEqual([
    {
      method: "POST",
      path: "service/tenants",
      body: {
        slug: "muller",
        name: "Müller",
        company: "Müller GmbH",
        contact: "Eva Müller",
        email: "eva@muller.example",
        note: "first line\nsecond line",
        ends_at: Date.parse("2027-06-15T23:59:59.999Z"),
        max_users: 50,
        max_connections: "unlimited",
        max_providers: 0,
        public_only: true,
      } satisfies TenantCreate,
    },
  ]);
  await screen.findByRole("heading", { name: "Müller", level: 1 });
});

test("a late answer to a new tenant does not lead away from another one", async () => {
  const user = userEvent.setup();
  const router = open("/service/tenants");
  await user.click(await screen.findByRole("button", { name: "New tenant" }));
  type("Name", "Umbrella");
  const { promise, resolve } = Promise.withResolvers<void>();
  held["POST service/tenants"] = promise;
  await user.click(button("Create tenant"));
  await act(() => router.navigate("/service/tenants/globex"));

  resolve();
  await waitFor(() => expect(tenants.some(({ slug }) => slug === "umbrella")).toBe(true));
  await waitFor(() => expect(queryClient.isMutating()).toBe(0));
  await reload();
  expect(router.state.location.pathname).toBe("/service/tenants/globex");
});

test("an edit sends the untouched fields as they are now and never whether it is suspended", async () => {
  const user = userEvent.setup();
  open("/service/tenants/globex");
  await user.click(await screen.findByRole("button", { name: "Edit" }));
  type("Name", "Globex Corporation");

  // Someone else resumes it and changes a quota while the dialog is open.
  tenants = tenants.map((tenant) =>
    tenant.slug === "globex" ? { ...tenant, suspended: false, max_users: 30 } : tenant,
  );
  await reload();
  await user.click(button("Save"));

  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]).toEqual({
    method: "PUT",
    path: "service/tenants/globex",
    body: { ...termsOf("globex"), name: "Globex Corporation", max_users: 30 },
  });
});

test("suspending names the open connections; resuming is one click", async () => {
  const user = userEvent.setup();
  open("/service/tenants/acme");
  await user.click(await screen.findByRole("button", { name: "Suspend" }));
  expect(screen.getByRole("alertdialog").textContent).toContain("2 open connections close at once.");
  await user.click(button("Suspend tenant"));
  await user.click(await screen.findByRole("button", { name: "Resume" }));

  await waitFor(() =>
    expect(sent).toEqual(
      [true, false].map((suspended) => ({
        method: "PUT",
        path: "service/tenants/acme/suspended",
        body: { suspended },
      })),
    ),
  );
});

test("open connections are counted again without a write", async () => {
  vi.useFakeTimers();
  open("/service/tenants/acme");
  await act(() => vi.advanceTimersByTimeAsync(100));
  const connections = () => screen.getByText("Connections").nextElementSibling?.textContent;
  expect(connections()).toBe("2 (no limit)");
  tenants[0] = { ...tenants[0]!, connections: 5, max_connections: 10 };
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(connections()).toBe("5 of 10");
});

test.each(["Resume", "Delete tenant"])("a refused %s says why, and the tenant stays", async (name) => {
  const user = userEvent.setup();
  const router = open("/service/tenants/globex");
  await screen.findByLabelText("Type globex to confirm");
  type("Type globex to confirm", "globex");
  refusal = `${name}: refused.`;
  await user.click(button(name));
  await screen.findByText(refusal);
  expect(sent).toHaveLength(1);
  expect(router.state.location.pathname).toBe("/service/tenants/globex");
  expect(button("Resume").disabled).toBe(false);
});

test("a tenant can be deleted only when suspended and its short name is typed", async () => {
  const user = userEvent.setup();
  open("/service/tenants/acme");
  const confirm = await screen.findByLabelText<HTMLInputElement>("Type acme to confirm");
  expect(confirm.disabled).toBe(true);
  expect(button("Delete tenant").disabled).toBe(true);
  cleanup();

  const router = open("/service/tenants/globex");
  await screen.findByLabelText("Type globex to confirm");
  for (const typed of ["", "glob", "Globex"]) {
    type("Type globex to confirm", typed);
    expect(button("Delete tenant").disabled, typed).toBe(true);
  }
  type("Type globex to confirm", "globex");
  expect(button("Delete tenant").disabled).toBe(false);
  // Someone else resumes it, with the short name typed.
  for (const suspended of [false, true]) {
    tenants = tenants.map((t) => (t.slug === "globex" ? { ...t, suspended } : t));
    await reload();
    expect(button("Delete tenant").disabled).toBe(!suspended);
  }
  await user.click(button("Delete tenant"));

  await waitFor(() => expect(router.state.location.pathname).toBe("/service/tenants"));
  expect(sent).toEqual([{ method: "DELETE", path: "service/tenants/globex", body: undefined }]);
});

test.each(["here", "by someone else"])(
  "a new tenant shows nothing of one with its short name that was deleted %s",
  async (where) => {
    const user = userEvent.setup();
    tenants[0] = { ...tenants[0]!, suspended: true, status: "suspended" };
    const router = open("/service/tenants/acme");
    await screen.findByRole("heading", { name: "openai" });
    if (where === "here") {
      type("Type acme to confirm", "acme");
      await user.click(button("Delete tenant"));
    } else {
      tenants = tenants.slice(1);
      await reload();
    }
    await waitFor(() => expect(router.state.location.pathname).toBe("/service/tenants"));

    await user.click(button("New tenant"));
    type("Name", "Acme");
    // Its own answer is still under way.
    held["GET service/tenants/acme/assignments"] = new Promise(() => {});
    await user.click(button("Create tenant"));
    await screen.findByRole("heading", { name: "Acme", level: 1 });
    expect(screen.queryByRole("heading", { name: "openai" })).toBeNull();
  },
);

test("an open page of a tenant whose short name has gone to a new one reads again", async () => {
  open("/service/tenants/acme/admin/users");
  const old = golden.users[0]!.username;
  await screen.findByText(old);
  // Another service admin deletes it and makes a new one; the list is the first to answer.
  tenants[0] = { ...tenants[0]!, id: 9 };
  users = [{ ...golden.users[0]!, username: "newcomer" }];
  await act(() => queryClient.refetchQueries({ queryKey: ["service/tenants"] }));
  await screen.findByText("newcomer");
  expect(screen.queryByText(old)).toBeNull();
});

test("an admin is invited through the tenant's own routes", async () => {
  const user = userEvent.setup();
  open("/service/tenants/acme");
  await user.click(await screen.findByRole("button", { name: "Invite an admin" }));
  // Every invite from here is one for an admin.
  expect(within(screen.getByRole("dialog")).queryByRole("checkbox")).toBeNull();
  type("Username", "ada");
  type("Display name", "Ada Lovelace");
  await user.click(button("Create user and invite"));

  await screen.findByText(golden.invite_created.invite);
  const base = "service/tenants/acme/admin";
  expect(sent).toEqual([
    {
      method: "POST",
      path: `${base}/users`,
      body: { username: "ada", display_name: "Ada Lovelace", group_ids: [], ends_at: null },
    },
    { method: "POST", path: `${base}/users/7/invites`, body: { is_admin: true } },
  ]);
});

const UNLIMITED: AssignmentInput = {
  models: "all",
  rpm: "unlimited",
  concurrency: "unlimited",
  budget: "unlimited",
  tokens_in: "unlimited",
  tokens_out: "unlimited",
  class: "normal",
  warn_percent: 80,
};

/** Each limit of the dialog: its label, what is typed and what is stored for it. */
const LIMITS = [
  ["rpm", "Requests per minute", "30", 30],
  ["concurrency", "Running at once", "3", 3],
  ["budget", "Budget per month (USD)", "12.5", 12_500_000],
  ["tokens_in", "Input tokens per month", "4000", 4000],
  ["tokens_out", "Output tokens per month", "5000", 5000],
] as const;

test("an assignment is made, changed with each limit set and unlimited, and withdrawn", async () => {
  const user = userEvent.setup();
  assignments = [];
  open("/service/tenants/acme");
  const assigned = async (body: AssignmentInput) => {
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sent.at(-1)).toEqual({
      method: "PUT",
      path: "service/tenants/acme/assignments/1",
      body,
    });
  };
  const edit = async () => user.click(button("Edit assignment of openai"));

  await user.click(await screen.findByRole("button", { name: "Assign provider" }));
  await user.click(button("Assign"));
  await assigned(UNLIMITED);

  await edit();
  for (const [, label, typed] of LIMITS) {
    await pick(user, label, "Value");
    type(`${label}, value`, typed);
  }
  await pick(user, "Models", "Chosen models");
  await pick(user, "Priority class", "High");
  type("Warning level, percent", "90");
  await user.click(button("Save"));
  const set: AssignmentInput = {
    ...UNLIMITED,
    ...Object.fromEntries(LIMITS.map(([field, , , stored]) => [field, stored])),
    // The one published model of openai; an unpublished one cannot be chosen.
    models: [1],
    class: "high",
    warn_percent: 90,
  };
  await assigned(set);

  // What is stored comes back into the form and is kept.
  await edit();
  await user.click(button("Save"));
  await assigned(set);

  await edit();
  for (const [, label] of LIMITS) await pick(user, label, "Unlimited");
  await pick(user, "Models", "All published models");
  await user.click(button("Save"));
  await assigned({ ...UNLIMITED, class: "high", warn_percent: 90 });

  await user.click(button("Withdraw openai"));
  expect(screen.getByRole("alertdialog").textContent).toContain(
    "Policies keep their blocks, but the models stop working.",
  );
  await user.click(button("Withdraw"));
  await waitFor(() => expect(screen.queryByRole("heading", { name: "openai" })).toBeNull());
  expect(sent.at(-1)).toMatchObject({
    method: "DELETE",
    path: "service/tenants/acme/assignments/1",
  });
});

test("a refused amount is not saved as another one", async () => {
  const user = userEvent.setup();
  open("/service/tenants/acme");
  await user.click(await screen.findByRole("button", { name: "Edit assignment of anthropic" }));
  await pick(user, "Budget per month (USD)", "Value");
  const amount = screen.getByLabelText("Budget per month (USD), value");
  await user.clear(amount);
  await user.type(amount, "1,000{Enter}");
  await user.click(button("Save"));
  expect(sent).toEqual([]);
  expect(screen.getByRole("alert").textContent).toBe("Enter an amount such as 2.50");

  // Another choice takes the refused amount with it.
  await pick(user, "Budget per month (USD)", "Unlimited");
  expect(screen.queryByRole("alert")).toBeNull();
  await pick(user, "Budget per month (USD)", "Value");
  type("Budget per month (USD), value", "1000");
  await user.click(button("Save"));
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]!.body).toMatchObject({ budget: 1_000_000_000 });
});

test("a chosen model that is not published is named and can be taken away", async () => {
  const user = userEvent.setup();
  assignments = [{ ...assignments[0]!, models: [1, 4] }];
  open("/service/tenants/acme");
  await screen.findByText(/^Chosen models: gpt-5, text-embedding-3-large \(not published\) ·/);
  await user.click(button("Edit assignment of openai"));
  await user.click(screen.getByRole("checkbox", { name: "text-embedding-3-large (not published)" }));
  await user.click(button("Save"));
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]!.body).toMatchObject({ models: [1] });
});

test("an assignment shows what this month has used", async () => {
  open("/service/tenants/acme");
  await screen.findByRole("heading", { name: "openai" });
  expect(screen.getByText("$103.14 of $2000")).toBeTruthy();
});

type Prices = Pick<Model, "price_in" | "price_cache_read" | "price_cache_write" | "price_out">;

const price = (price_in: number | null, price_cache_read: number | null): Prices => ({
  price_in,
  price_cache_read,
  price_cache_write: null,
  price_out: price_in,
});

test.each<[string, Prices, AssignmentInput["budget"], boolean]>([
  ["no prices", price(null, null), 1_000_000, true],
  ["prices of 0", price(0, 0), 1_000_000, true],
  ["one price above 0", price(0, 1), 1_000_000, false],
  ["no budget", price(null, null), "unlimited", false],
])("says that the budget does not limit a model with %s: %s", async (_, prices, budget, hint) => {
  const user = userEvent.setup();
  models = [{ ...golden.models[0]!, ...prices }];
  assignments = [{ ...assignments[0]!, ...UNLIMITED, budget, monthly: [] }];
  open("/service/tenants/acme");
  await screen.findByRole("heading", { name: "openai" });
  const said = () => screen.queryByText("The budget does not limit gpt-5: no price above 0.");
  expect(said() !== null).toBe(hint);
  if (!hint) return;

  await user.click(button("Edit assignment of openai"));
  await user.click(button("Set token limits"));
  expect(screen.getByLabelText<HTMLInputElement>("Input tokens per month, value").value).not.toBe("");
  // Still true, and there is nothing left to offer.
  expect(within(screen.getByRole("dialog")).queryByText(/does not limit gpt-5/)).not.toBeNull();
  expect(within(screen.getByRole("dialog")).queryByRole("button", { name: "Set token limits" })).toBeNull();
  await user.click(button("Save"));
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]!.body).toMatchObject({ budget, tokens_in: 10_000_000, tokens_out: 2_000_000 });
});

test("a tenant that is not served shows dashes and unknown use, and cannot be opened", async () => {
  tenants = [{ ...tenants[0]!, status: "unavailable", users: null, providers: null }];
  assignments = [{ ...assignments[0]!, monthly: [] }];
  open("/service/tenants/acme");
  await screen.findByText("$2000, use not known");
  for (const quota of ["Users", "Own providers"]) {
    expect(screen.getByText(quota).nextElementSibling?.textContent, quota).toBe("—");
  }
  expect(screen.queryByRole("link", { name: "Open" })).toBeNull();
  expect(button("Invite an admin").disabled).toBe(true);
});

test("an assignment that is withdrawn meanwhile closes its dialog", async () => {
  const user = userEvent.setup();
  open("/service/tenants/acme");
  await user.click(await screen.findByRole("button", { name: "Edit assignment of openai" }));
  expect(screen.getByRole("dialog")).toBeTruthy();

  const before = assignments;
  assignments = before.slice(1);
  await reload();
  expect(screen.queryByRole("dialog")).toBeNull();
  // Assigned again, it does not open by itself.
  assignments = before;
  await reload();
  await screen.findByRole("heading", { name: "openai" });
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a new assignment does not replace one that was made meanwhile", async () => {
  const user = userEvent.setup();
  const [theirs] = assignments;
  assignments = [];
  open("/service/tenants/acme");
  await user.click(await screen.findByRole("button", { name: "Assign provider" }));
  assignments = [theirs!];
  await reload();
  await user.click(button("Assign"));
  expect((await screen.findByRole("alert")).textContent).toContain("assigned or deleted meanwhile");
  expect(sent).toEqual([]);

  await pick(user, "Provider", "anthropic");
  await user.click(button("Assign"));
  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]!.path).toBe("service/tenants/acme/assignments/2");
});

test("only a provider that is not assigned yet can be assigned", async () => {
  open("/service/tenants/acme");
  await screen.findByRole("heading", { name: "openai" });
  expect(button("Assign provider").disabled).toBe(false);

  assignments = golden.providers.map((provider) => ({
    ...assignments[0]!,
    provider_id: provider.id,
    provider: provider.name,
    monthly: [],
  }));
  await reload();
  expect(button("Assign provider").disabled).toBe(true);
});
