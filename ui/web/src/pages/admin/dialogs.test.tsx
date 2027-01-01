// @vitest-environment jsdom
import type { OnNewHost, Provider } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import type { ReactNode } from "react";
import { expect, test, vi } from "vitest";

import { inScope, reload } from "../../test-queries";
import { Groups } from "./Groups";
import { Providers } from "./Providers";
import { Users } from "./Users";
import { EndpointDialog } from "./providers/EndpointDialog";
import { ModelDialog } from "./providers/ModelDialog";

const show = (node: ReactNode) => render(node, { wrapper: inScope() });

test("publishing again after refused prices makes no second model", async () => {
  const sent: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const { published } = JSON.parse(init.body as string);
    sent.push(`${init.method} ${url.split("/api/")[1]} ${published}`);
    if (sent.length !== 2) return Response.json({ ...golden.models[0], id: 77 });
    const error = { message: "This price is too large", model_id: 77 };
    return Response.json({ error }, { status: 400 });
  });
  const close = vi.fn();
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ upstream: "gpt-5" }}
      models={golden.models}
      onClose={close}
    />,
  );
  const user = userEvent.setup();

  await user.type(screen.getByLabelText("Input price"), "1");
  await user.click(screen.getByRole("button", { name: "Publish" }));
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("This price is too large");

  await user.click(screen.getByRole("button", { name: "Publish" }));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(sent).toEqual([
    "POST admin/models false",
    "PUT admin/prices undefined",
    "PUT admin/models/77 false",
    "PUT admin/prices undefined",
    "PUT admin/models/77 true",
  ]);
});

test("a global model without all four prices is refused at the prices", async () => {
  const refusal = "A global model can be published only with all four prices.";
  vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    const { published } = JSON.parse(init.body as string);
    if (published !== true) return Response.json({ ...golden.models[0], id: 77 });
    return Response.json({ error: { code: "prices_missing", message: refusal } }, { status: 409 });
  });
  const close = vi.fn();
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ upstream: "gpt-5" }}
      models={golden.models}
      onClose={close}
    />,
  );
  await userEvent.setup().click(screen.getByRole("button", { name: "Publish" }));
  const prices = screen.getByRole("group", { name: "Prices in USD per 1M tokens" });
  expect((await within(prices).findByRole("alert")).textContent).toBe(refusal);
  await screen.findByText("Add the missing prices.");
  expect(close).not.toHaveBeenCalled();
});

test.each<[string, string, string, object[]]>([
  // Another admin may have changed the price since the dialog opened.
  ["a description edit sends no price", "Description", "x", []],
  [
    "a typed price is sent with the others as they are",
    "Output price",
    "2",
    [
      {
        model_id: 1,
        price_in: 1_250_000,
        price_cache_read: 125_000,
        price_cache_write: null,
        price_out: 2_000_000,
      },
    ],
  ],
])("saving a published model: %s", async (name, label, text, expected) => {
  const sent: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url.endsWith("prices")) sent.push(...JSON.parse(init.body as string));
    return Response.json(golden.models[0]);
  });
  const close = vi.fn();
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ model: golden.models[0]! }}
      models={golden.models}
      onClose={close}
    />,
  );
  const user = userEvent.setup();
  const field = screen.getByLabelText(label);
  await user.clear(field);
  await user.type(field, text);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(sent, name).toStrictEqual(expected);
});

test("a long upstream name leaves a display name that the server takes", () => {
  // 200 characters, each two UTF-16 units: cutting by units would leave 50, or half of one.
  const upstream = "\u{1f999}".repeat(200);
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ upstream }}
      models={golden.models}
      onClose={vi.fn()}
    />,
  );
  const name = screen.getByLabelText<HTMLInputElement>("Display name");
  expect(name.value).toBe("\u{1f999}".repeat(100));
});

test.each<[string, (user: UserEvent) => Promise<void>, string | null]>([
  ["a new key", (user) => user.type(screen.getByLabelText("API key"), "sk-new"), "sk-new"],
  [
    "removing it",
    (user) => user.click(screen.getByRole("checkbox", { name: "Remove the stored key" })),
    null,
  ],
])("a stored key does not follow to another host without %s", async (_, decide, sent) => {
  const provider = golden.providers[1]!;
  const bodies: { api_key?: string | null }[] = [];
  vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    bodies.push(JSON.parse(init.body as string));
    return Response.json(provider.endpoints[0]);
  });
  const close = vi.fn();
  show(
    <EndpointDialog
      provider={provider}
      endpoint={provider.endpoints[0]!}
      onCreated={vi.fn()}
      onClose={close}
    />,
  );
  const user = userEvent.setup();
  const key = screen.getByLabelText<HTMLInputElement>("API key");
  const url = screen.getByLabelText("Base URL");
  screen.getByText("A key is stored. Leave empty to keep it.");

  await user.clear(url);
  await user.type(url, "https://proxy.example.com/v1");
  screen.getByText(/entered for another scheme, host or port/);
  expect(screen.queryByText(/Leave empty to keep it/)).toBeNull();
  await user.click(screen.getByRole("button", { name: "Save" }));
  expect(key.validity.valueMissing).toBe(true);
  expect(bodies).toEqual([]);

  await decide(user);
  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(close).toHaveBeenCalled());
  expect(bodies.map((body) => body.api_key)).toEqual([sent]);
});

/**
 * The providers page over `providers` and what `assigned` answers for the global ones; returns
 * what it writes. A created provider joins the list.
 */
function showProviders(
  providers: Provider[] = golden.providers,
  assigned = () => Response.json([]),
) {
  const writes: unknown[] = [];
  let list = providers;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "POST" || init.method === "PUT") {
      const body = JSON.parse(init.body as string);
      writes.push(body);
      if (init.method === "PUT") return Response.json(providers[0]);
      const created = { ...golden.providers[0]!, ...body, id: 9, endpoints: [] };
      list = [...list, created];
      return Response.json(created);
    }
    if (url.endsWith("assigned-providers")) return assigned();
    if (url.endsWith("providers")) return Response.json(list);
    return Response.json(golden.models);
  });
  show(<Providers />);
  return writes;
}

test("global providers show below none of the own ones, and Refresh reloads them", async () => {
  let global: object[] = [];
  showProviders([], () => Response.json(global));
  await screen.findByText(/No providers yet/);

  const refresh = screen.getByRole("button", { name: "Refresh" });
  const user = userEvent.setup();
  global = [golden.assigned_providers[0]!];
  await user.click(refresh);
  const card = await screen.findByRole("region", { name: "openai, provided by your service" });
  expect(screen.queryByText(/No providers yet/)).toBeNull();
  within(card).getByText("healthy");

  global = [{ ...golden.assigned_providers[0]!, health: "unhealthy" }];
  await user.click(refresh);
  await within(card).findByText("unhealthy");
});

test("the own providers stay usable when the global ones cannot be read", async () => {
  showProviders(golden.providers, () => new Response("down", { status: 503 }));
  await screen.findByRole("alert");
  screen.getByRole("button", { name: `Edit provider ${golden.providers[0]!.name}` });
});

test.each<[string, boolean, string]>([
  ["assigned", true, "anthropic/claude-haiku-4-5"],
  ["withdrawn", false, "claude-haiku-4-5"],
])("the default public name beside a global model that is %s", async (state, kept, expected) => {
  const global = golden.assigned_providers[1]!;
  const models = global.models.map((model) => ({ ...model, assigned: kept }));
  showProviders(golden.providers, () => Response.json([{ ...global, models }]));
  await screen.findByRole("region", { name: "anthropic, provided by your service" });
  await userEvent.setup().click(screen.getByRole("button", { name: "Publish claude-haiku-4-5" }));
  expect(screen.getByLabelText<HTMLInputElement>("Public name").value, state).toBe(expected);
});

test("a new provider's endpoint dialog leaves the focus where the provider one was opened", async () => {
  showProviders();
  const user = userEvent.setup();
  const opener = await screen.findByRole("button", { name: "New provider" });

  await user.click(opener);
  await user.keyboard("lab{Enter}");
  await screen.findByRole("dialog", { name: "New endpoint of lab" });
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));
});

const perUserSwitch = () => screen.getByRole("switch", { name: "Per-user token required" });
const newHostSelect = () =>
  screen.queryByRole<HTMLButtonElement>("combobox", {
    name: "When an endpoint moves to a new host",
  });

test.each<[string, (user: UserEvent) => Promise<void>, boolean, string | null]>([
  ["the switch left off", async () => {}, false, null],
  [
    "the switch turned on and off again",
    async (user) => {
      await user.click(perUserSwitch());
      await user.click(perUserSwitch());
    },
    false,
    null,
  ],
  ["the switch on", (user) => user.click(perUserSwitch()), true, "delete"],
  [
    "keeping the tokens",
    async (user) => {
      await user.click(perUserSwitch());
      await user.click(newHostSelect()!);
      await user.click(screen.getByRole("option", { name: /^Keep the user tokens/ }));
    },
    true,
    "keep",
  ],
])("a new provider is sent with its token options: %s", async (_, decide, on, choice) => {
  const writes = showProviders();
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "New provider" }));
  await user.type(screen.getByLabelText("Name"), "lab");
  await decide(user);
  expect(newHostSelect() !== null).toBe(on);
  await user.click(screen.getByRole("button", { name: "Create and add an endpoint" }));

  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]).toStrictEqual({ name: "lab", per_user_token: on, tokens_on_new_host: choice });
});

test("a stored choice for new hosts is shown fixed and sent unchanged", async () => {
  const [openai, ...others] = golden.providers;
  const writes = showProviders([{ ...openai!, tokens_on_new_host: "keep" }, ...others]);
  const user = userEvent.setup();
  const edit = await screen.findByRole("button", { name: "Edit provider openai" });
  const badge = screen.getByText("per-user tokens");
  expect(badge.closest("[aria-label]")!.getAttribute("aria-label")).toBe("openai");

  await user.click(edit);
  screen.getByRole("dialog", { name: "Edit provider" });
  await user.click(perUserSwitch());
  const select = newHostSelect()!;
  expect(select.disabled).toBe(true);
  expect(select.textContent).toBe("Keep the user tokens and send them there");
  screen.getByText("Fixed since the switch was first turned on.");
  await user.click(screen.getByRole("button", { name: "Save" }));

  await waitFor(() => expect(writes).toHaveLength(1));
  expect(writes[0]).toStrictEqual({
    name: "openai",
    per_user_token: false,
    tokens_on_new_host: "keep",
  });
});

const showEndpoint = (provider: Provider) =>
  show(
    <EndpointDialog
      provider={provider}
      endpoint={provider.endpoints[0]!}
      onCreated={vi.fn()}
      onClose={vi.fn()}
    />,
  );

test.each<[OnNewHost | null, boolean, string | null]>([
  [
    "delete",
    true,
    "This is a new host. All stored user tokens of openai, if any, are deleted when you save.",
  ],
  ["keep", false, "This is a new host. Stored user tokens of openai will be sent to it."],
  [null, false, null],
])(
  "another host with the stored choice %s and the switch on: %s",
  async (choice, on, warning) => {
    const openai = golden.providers[0]!;
    showEndpoint({ ...openai, per_user_token: on, tokens_on_new_host: choice });
    const user = userEvent.setup();
    const url = screen.getByLabelText("Base URL");
    expect(screen.queryByText(/This is a new host/)).toBeNull();

    await user.clear(url);
    await user.type(url, "https://proxy.example.com/v1");
    expect(screen.queryByText(/This is a new host/)?.textContent ?? null).toBe(warning);

    await user.clear(url);
    await user.type(url, "https://api.openai.com/v2");
    expect(screen.queryByText(/This is a new host/)).toBeNull();
  },
);

test.each<[string, number, boolean, boolean]>([
  ["a key, switch on", 0, true, false],
  ["no authentication, switch on", 2, true, true],
  ["no authentication, switch off", 2, false, false],
])("the endpoint dialog says what a user token is for: %s", (_, index, on, unsent) => {
  showEndpoint({ ...golden.providers[index]!, per_user_token: on });
  const keyHelp = "Only for discovering models and for Test. Requests carry each user's own token.";
  expect(screen.queryByText(keyHelp) !== null).toBe(on);
  const note = "Without authentication no user token is sent.";
  expect(screen.queryByText(note) !== null).toBe(unsent);
});

test("deleting a key from the open user sheet keeps the focus in the sheet", async () => {
  let keys = golden.user_keys;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "DELETE") {
      keys = keys.slice(1);
      return new Response(null, { status: 204 });
    }
    if (url.endsWith("keys")) return Response.json(keys);
    if (url.endsWith("seat-invites")) return Response.json([]);
    return Response.json(url.endsWith("groups") ? golden.groups : golden.users);
  });
  show(<Users />);
  const user = userEvent.setup();
  const opener = await screen.findByRole("button", { name: "Keys and invites of alice" });

  await user.click(opener);
  const remove = await screen.findByRole("button", { name: `Delete key ${keys[0]!.name}` });
  await user.click(remove);
  await user.click(screen.getByRole("button", { name: "Delete key" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());

  // The delete took its own button along; the sheet behind the confirmation is still open.
  const sheet = screen.getByRole("dialog");
  await waitFor(() => expect(sheet.contains(document.activeElement)).toBe(true));
  await user.tab();
  expect(sheet.contains(document.activeElement), "after Tab").toBe(true);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));
});

test("the user sheet sets and checks the tokens of that user", async () => {
  const sent: string[] = [];
  let set_at: number | null = null;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const path = url.split("/api/")[1]!;
    if (init.method !== "GET") {
      sent.push(`${init.method} ${path}`);
      if (init.method === "POST") return Response.json(golden.token_check);
      if (init.method === "DELETE") {
        set_at = null;
        return new Response(null, { status: 204 });
      }
      set_at = golden.provider_tokens[0]!.set_at;
      return Response.json(golden.provider_tokens[0]);
    }
    if (path.endsWith("tokens")) {
      return Response.json([{ ...golden.provider_tokens[0], set_at }]);
    }
    if (path.endsWith("keys")) return Response.json([]);
    if (path.endsWith("seat-invites")) return Response.json([]);
    return Response.json(path.endsWith("groups") ? golden.groups : golden.users);
  });
  show(<Users />);
  const user = userEvent.setup();

  await user.click(await screen.findByRole("button", { name: "Keys and invites of bob" }));
  const field = await screen.findByLabelText("Token for openai");
  const row = field.closest("li");
  await user.type(field, "sk-bob{Enter}");

  await waitFor(() =>
    expect(sent).toEqual(["PUT admin/users/2/tokens/1", "POST admin/users/2/tokens/1/check"]),
  );
  // The field is gone; the focus trap of the sheet had dropped the focus on the panel.
  await waitFor(() => expect(document.activeElement).toBe(row));

  // The dialog's button is gone with the token: the dialog returns to the row around it.
  await user.click(screen.getByRole("button", { name: "Remove the token for openai" }));
  await user.click(screen.getByRole("button", { name: "Remove token" }));
  await screen.findByText("token missing");
  await waitFor(() => expect(document.activeElement).toBe(row));
});

test("the provider card lists who has no token, also from the keyboard", async () => {
  const [openai, anthropic, ...others] = golden.providers;
  const tokens_missing = [
    { user_id: 2, username: "bob" },
    { user_id: 3, username: "carol" },
  ];
  showProviders([
    { ...openai!, tokens_missing },
    { ...anthropic!, per_user_token: true },
    ...others,
  ]);
  const user = userEvent.setup();
  const badge = await screen.findByRole("button", { name: "2 without a token for openai" });
  // No badge at a provider that misses nobody.
  expect(screen.getAllByRole("button", { name: /without a token/ })).toEqual([badge]);
  const names = async () => {
    const panel = await screen.findByRole("dialog", { name: "Without a token for openai" });
    return within(panel).getAllByRole("listitem").map((item) => item.textContent);
  };

  badge.focus();
  await user.keyboard("{Enter}");
  expect(await names()).toEqual(["bob", "carol"]);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(badge));
  expect(screen.queryByRole("dialog")).toBeNull();

  await user.click(badge);
  expect(await names()).toEqual(["bob", "carol"]);
});

test("group members are picked by username, as display names need not be unique", async () => {
  const users = golden.users.map((user) => ({ ...user, display_name: "Alex Kim" }));
  vi.stubGlobal("fetch", async (url: string) =>
    Response.json(url.endsWith("users") ? users : golden.groups),
  );
  show(<Groups />);
  await userEvent.click(await screen.findByRole("button", { name: "New group" }));

  const labels = screen.getAllByRole("checkbox").map((box) => box.closest("label")!.textContent);
  expect(labels).toEqual(golden.users.map((user) => user.username));
});

test("editing a group sends only what the admin changed, even after a list refresh", async () => {
  let groups = golden.groups;
  let users = golden.users;
  const sent: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (init?.body) {
      sent.push(JSON.parse(init.body as string));
      return Response.json(groups[0]);
    }
    return Response.json(url.endsWith("users") ? users : groups);
  });
  const dave = { ...golden.users[2]!, id: 4, username: "dave" };
  show(<Groups />);
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Edit engineering" }));

  // Remove alice, add carol, toggle bob off and back on, rename.
  await user.click(screen.getByRole("checkbox", { name: "alice" }));
  await user.click(screen.getByRole("checkbox", { name: "carol" }));
  await user.click(screen.getByRole("checkbox", { name: "bob" }));
  await user.click(screen.getByRole("checkbox", { name: "bob" }));
  const name = screen.getByLabelText("Name");
  await user.clear(name);
  await user.type(name, "platform");

  // Meanwhile dave joined by seat code and the list refreshed.
  groups = groups.map((g, i) => (i === 0 ? { ...g, user_ids: [...g.user_ids, dave.id] } : g));
  users = [...golden.users, dave];
  await reload();
  expect(screen.getByRole("checkbox", { name: "alice" }).getAttribute("aria-checked")).toBe("false");
  expect(screen.getByRole("checkbox", { name: "bob" }).getAttribute("aria-checked")).toBe("true");
  expect(screen.getByRole("checkbox", { name: "carol" }).getAttribute("aria-checked")).toBe("true");
  expect(screen.getByRole("checkbox", { name: "dave" }).getAttribute("aria-checked")).toBe("true");

  await user.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(sent).toEqual([{ name: "platform", add_user_ids: [3], remove_user_ids: [1] }]);
});

test.each([
  ["edit", "Edit engineering", "Save", "add_user_ids"],
  ["new", "New group", "Create group", "user_ids"],
] as const)(
  "%s group: a ticked user who is deleted meanwhile is not sent",
  async (mode, open, submit, field) => {
    let users = golden.users;
    const sent: Record<string, unknown>[] = [];
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (init?.body) {
        sent.push(JSON.parse(init.body as string));
        return Response.json(golden.groups[0]);
      }
      return Response.json(url.endsWith("users") ? users : golden.groups);
    });
    show(<Groups />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: open }));
    if (mode === "new") await user.type(screen.getByLabelText("Name"), "x");
    await user.click(screen.getByRole("checkbox", { name: "carol" }));
    users = golden.users.filter((u) => u.username !== "carol");
    await reload();
    expect(screen.queryByRole("checkbox", { name: "carol" })).toBeNull();
    await user.click(screen.getByRole("button", { name: submit }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sent[0]![field]).toEqual([]);
  },
);
