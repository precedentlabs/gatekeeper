// @vitest-environment jsdom
import type {
  ApiErrorBody,
  AssignedProvider,
  Block,
  Policy,
  PolicyCreate,
} from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { createMemoryRouter } from "react-router";
import { RouterProvider } from "react-router/dom";
import { beforeEach, expect, test, vi } from "vitest";

import { queryClient } from "../../api/query";
import { inScope } from "../../test-queries";
import { Policies } from "./Policies";

const [engineering, night] = golden.policies as [Policy, Policy];
const [GROUP, ANTHROPIC, CLAUDE] = engineering.blocks.map(({ id }) => id) as [string, string, string];

let stored: Policy[];
/** The bodies of all PUT requests. */
let puts: Policy[];
let posts: PolicyCreate[];
/** The paths of all DELETE requests. */
let deletes: string[];
/** Answers a PUT or POST instead of storing it. */
let refuse: (() => ApiErrorBody["error"]) | undefined;
/** Keeps a PUT or POST without an answer until it resolves. */
let hold: Promise<void> | undefined;
/** The list that cannot be read. */
let failing: string | undefined;
let assigned: AssignedProvider[];

const invalid = (message: string, block_id: string): ApiErrorBody["error"] => ({
  message,
  type: "invalid_request_error",
  param: null,
  code: "invalid_policy",
  block_id,
});

beforeEach(() => {
  stored = structuredClone([engineering, night]);
  puts = [];
  posts = [];
  deletes = [];
  refuse = undefined;
  hold = undefined;
  failing = undefined;
  assigned = [];
  // As on plain HTTP under a name that is not a loopback one: without `randomUUID`.
  const { crypto } = globalThis;
  vi.stubGlobal("crypto", { getRandomValues: crypto.getRandomValues.bind(crypto) });
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const path = url.replace("/gatekeeper/api/admin/", "");
    if (init.method === "DELETE") {
      deletes.push(path);
      stored = stored.filter(({ id }) => path !== `policies/${id}`);
      return new Response(null, { status: 204 });
    }
    if (init.method === "POST") {
      const sent = JSON.parse(init.body as string) as PolicyCreate;
      posts.push(sent);
      await hold;
      if (refuse) return Response.json({ error: refuse() }, { status: 400 });
      const created = { ...sent, id: "created", version: 1 };
      stored = [...stored, created];
      return Response.json(created);
    }
    if (init.method === "PUT") {
      const sent = JSON.parse(init.body as string) as Policy;
      puts.push(sent);
      await hold;
      const current = stored.find(({ id }) => id === sent.id)!;
      const error =
        refuse?.() ??
        (sent.version === current.version
          ? undefined
          : { ...invalid("The policy was changed", ""), code: "policy_changed" });
      if (error) return Response.json({ error }, { status: 400 });
      // Another order than the one sent, as from a table keyed by id, and positions a little off.
      const blocks = sent.blocks.map((b) => ({ ...b, x: b.x + 1e-12 })).toReversed();
      const answer = { ...sent, version: sent.version + 1, blocks };
      stored = stored.map((policy) => (policy.id === sent.id ? answer : policy));
      return Response.json(answer);
    }
    if (path === failing) return new Response("down", { status: 503 });
    const lists: Record<string, unknown> = {
      ...golden,
      policies: stored,
      "assigned-providers": assigned,
    };
    return Response.json(lists[path]);
  });
});

function open(path = `/admin/policies/${engineering.id}`) {
  const router = createMemoryRouter(
    [
      { path: "/", element: <p>Overview</p> },
      { path: "/admin/policies/:id?", element: <Policies /> },
    ],
    { initialEntries: [path] },
  );
  render(<RouterProvider router={router} />, { wrapper: inScope() });
  return { router, user: userEvent.setup({ pointerEventsCheck: 0 }) };
}

const block = (id: string) => screen.getByTestId(`rf__node-${id}`);
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const panel = (name: string) => within(screen.getByRole("complementary", { name: `Settings of ${name}` }));

async function choose(user: UserEvent, select: HTMLElement, option: string) {
  select.focus();
  await user.keyboard("{Enter}");
  (await screen.findByRole("option", { name: option })).focus();
  await user.keyboard("{Enter}");
}

async function openBlock(user: UserEvent, id: string) {
  await screen.findByLabelText("Name");
  block(id).focus();
  await user.keyboard("{Enter}");
}

async function rename(user: UserEvent, name: string) {
  const input = await screen.findByLabelText("Name");
  await user.clear(input);
  await user.type(input, name);
}

test("a block is added, linked, limited and unlinked with the keyboard alone", async () => {
  const { user } = open();
  await user.type(await screen.findByRole("combobox", { name: /^Search users/ }), "bob{Enter}");
  const settings = panel("Bob Keller");
  expect(settings.getByText(/Link it to a provider/)).toBeTruthy();

  settings.getByRole("button", { name: "Add link" }).focus();
  await user.keyboard("{Enter}");
  (await screen.findByRole("menuitem", { name: "local" })).focus();
  await user.keyboard("{Enter}");
  expect(settings.queryByText(/Grants nothing/)).toBeNull();

  await choose(user, settings.getByRole("combobox", { name: "Requests per minute" }), "Value");
  const value = settings.getByRole("spinbutton", { name: "Requests per minute, value" });
  await user.clear(value);
  await user.type(value, "0");
  expect(settings.getByRole("alert").textContent).toMatch(/whole number from 1/);
  await user.clear(value);
  await user.type(value, "10");
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  const bob = puts[0]!.blocks.find((b) => b.kind === "user" && b.user_id === 2)!;
  expect(bob.settings.rpm).toBe(10);
  const local = engineering.blocks[3]!.id;
  expect(puts[0]!.edges).toEqual([...engineering.edges, { from: bob.id, to: local }]);
  await waitFor(() => expect(screen.queryByText("unsaved changes")).toBeNull());

  await user.click(settings.getByRole("button", { name: "Remove link to local" }));
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(2));
  expect(puts[1]).toMatchObject({ version: 4, edges: engineering.edges });
});

test("a model dragged onto the canvas is added and linked to its provider", async () => {
  const { user } = open();
  const data = new Map<string, string>();
  const dataTransfer = {
    setData: (type: string, value: string) => data.set(type, value),
    getData: (type: string) => data.get(type) ?? "",
  };
  const { public_name, id: model_id } = golden.models[2]!;
  fireEvent.dragStart(await screen.findByRole("option", { name: public_name }), { dataTransfer });
  fireEvent.drop(screen.getByTestId("rf__wrapper"), { dataTransfer });
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  const added = puts[0]!.blocks.at(-1)!;
  expect(added).toMatchObject({ kind: "model", model_id });
  const local = engineering.blocks[3]!.id;
  expect(puts[0]!.edges).toEqual([...engineering.edges, { from: local, to: added.id }]);
});

test("the timezone and the settings of groups and providers are saved", async () => {
  const { user } = open();
  await openBlock(user, GROUP);
  const group = panel("engineering");
  await choose(user, group.getByRole("combobox", { name: "Count limits" }), "Shared by the group");
  await choose(user, group.getByRole("combobox", { name: "Priority class" }), "Low");
  await openBlock(user, ANTHROPIC);
  await user.click(panel("anthropic").getByRole("switch", { name: /^All models/ }));
  await choose(user, screen.getByRole("combobox", { name: /^Timezone/ }), "Asia/Tokyo");
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  const [first, second, ...others] = engineering.blocks as [Block, Block, ...Block[]];
  expect(puts[0]).toEqual({
    ...engineering,
    timezone: "Asia/Tokyo",
    blocks: [
      { ...first, settings: { ...first.settings, counting: "shared", qos: "low" } },
      { ...second, settings: { ...second.settings, all_models: true } },
      ...others,
    ],
  });
});

test("the monthly limits are entered, shown in the block, cleared and saved", async () => {
  const { user } = open();
  await openBlock(user, GROUP);
  const settings = panel("engineering");
  const limits = [
    ["Budget per month (USD)", "textbox", "500"],
    ["Input tokens per month", "spinbutton", "10000000"],
    ["Output tokens per month", "spinbutton", "2000000"],
  ] as const;
  for (const [name, role, text] of limits) {
    await choose(user, settings.getByRole("combobox", { name }), "Value");
    const value = settings.getByRole(role, { name: `${name}, value` });
    await user.clear(value);
    await user.type(value, text);
  }
  expect(block(GROUP).textContent).toContain("Per month$500, 10M in, 2M out");
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  expect(puts[0]!.blocks[0]!.settings).toMatchObject({
    budget: 500_000_000,
    tokens_in: 10_000_000,
    tokens_out: 2_000_000,
  });
  await waitFor(() => expect(screen.queryByText("unsaved changes")).toBeNull());

  for (const [name] of limits) {
    await choose(user, settings.getByRole("combobox", { name }), "Inherit");
  }
  expect(block(GROUP).textContent).toContain("Per monthinherits");
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(2));
  expect(puts[1]!.blocks).toEqual(engineering.blocks);
});

test("a budget that limits nothing names the model and opens the token limits", async () => {
  const { user } = open();
  // The group may use every model of `local`, whose only one has no price.
  await openBlock(user, GROUP);
  const budget = panel("engineering").getByRole("combobox", { name: "Budget per month (USD)" });
  const hint = "The budget does not limit qwen3-coder. Set token limits.";
  expect(within(block(GROUP)).queryByLabelText(hint)).toBeNull();
  await choose(user, budget, "Value");
  expect(within(block(GROUP)).getByLabelText(hint).title).toBe(hint);

  // Also from the settings of another block, and with none open.
  for (const close of [false, true]) {
    await openBlock(user, ANTHROPIC);
    if (close) await user.click(button("Close settings"));
    // By label: jsdom measures no block, so React Flow keeps them hidden, without roles.
    await user.click(within(block(GROUP)).getByLabelText(hint));
    const input = panel("engineering").getByRole("combobox", { name: "Input tokens per month" });
    expect(document.activeElement, `closed: ${close}`).toBe(input);
  }

  const input = panel("engineering").getByRole("combobox", { name: "Input tokens per month" });
  await choose(user, input, "Value");
  expect(block(GROUP).textContent).not.toContain("does not limit");
});

const COUNT_ERROR = "Enter a whole number from 1 to 4,294,967,295.";

test.each([
  ["Requests per minute", "2.5", "spinbutton", "rpm", COUNT_ERROR, "25", 25],
  ["Requests per minute", "5000000000", "spinbutton", "rpm", COUNT_ERROR, "5000", 5000],
  ["Budget per month (USD)", "50,00", "textbox", "budget", "Enter an amount such as 2.50", "50.00", 50_000_000],
] as const)("%s: Save sends nothing for the refused text %s, which stays until it is corrected", async (
  name,
  refused,
  role,
  setting,
  error,
  corrected,
  stored,
) => {
  const { user } = open();
  await rename(user, "Mine");
  await openBlock(user, GROUP);
  const settings = panel("engineering");
  await choose(user, settings.getByRole("combobox", { name }), "Value");
  const field = () => settings.getByRole<HTMLInputElement>(role, { name: `${name}, value` });
  await user.clear(field());
  await user.type(field(), refused);
  await user.click(button("Save"));
  expect(puts).toEqual([]);

  field().focus();
  await user.tab();
  expect(document.activeElement).not.toBe(field());
  expect(field().value).toBe(refused);
  expect(settings.getByText(error)).toBeTruthy();

  await user.clear(field());
  await user.type(field(), corrected);
  expect(settings.queryByText(error)).toBeNull();
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  const [group, ...others] = engineering.blocks as [Block, ...Block[]];
  expect(puts[0]!.blocks).toEqual([
    { ...group, settings: { ...group.settings, [setting]: stored } },
    ...others,
  ]);
});

test("a refused limit as the only edit blocks Save, focuses the field, and clears on Discard or mode switch", async () => {
  const { user } = open();
  await openBlock(user, GROUP);
  const rpm = () =>
    panel("engineering").getByRole<HTMLInputElement>("spinbutton", {
      name: "Requests per minute, value",
    });
  const mode = () => panel("engineering").getByRole("combobox", { name: "Requests per minute" });
  const unload = () => window.dispatchEvent(new Event("beforeunload", { cancelable: true }));

  await user.clear(rpm());
  await user.type(rpm(), "2.5");
  expect(screen.getByText("unsaved changes")).toBeTruthy();
  expect(unload()).toBe(false);

  // Changing another setting keeps the refused text; Save focuses the refused field and sends nothing.
  await choose(user, panel("engineering").getByRole("combobox", { name: "Priority class" }), "Low");
  await user.click(button("Save"));
  expect(puts).toEqual([]);
  expect(document.activeElement).toBe(rpm());

  // Another block selected: Save reopens the refused block and focuses the field.
  await openBlock(user, ANTHROPIC);
  await user.click(button("Save"));
  expect(puts).toEqual([]);
  expect(document.activeElement).toBe(rpm());
  expect(rpm().value).toBe("2.5");
  expect(panel("engineering").getByText(COUNT_ERROR)).toBeTruthy();

  await user.click(button("Discard"));
  await user.click(await screen.findByRole("button", { name: "Discard changes" }));
  expect(screen.queryByText("unsaved changes")).toBeNull();
  expect(unload()).toBe(true);

  // Switching the mode clears the refused state so Save can send again.
  await openBlock(user, GROUP);
  await user.clear(rpm());
  await user.type(rpm(), "2.5");
  await choose(user, mode(), "Inherit");
  await choose(user, mode(), "Value");
  expect(screen.queryByText("unsaved changes")).toBeNull();
  await choose(user, mode(), "Unlimited");
  await user.click(button("Save"));
  await waitFor(() => expect(puts).toHaveLength(1));
  expect(puts[0]!.blocks[0]!.settings.rpm).toBe("unlimited");
});

test("Delete removes the selected block, but not from its settings, a list or a dialog", async () => {
  const { user } = open();
  await rename(user, "Mine");
  await openBlock(user, ANTHROPIC);
  panel("anthropic").getByRole("combobox", { name: "Priority class" }).focus();
  await user.keyboard("{Delete}");
  expect(block(ANTHROPIC)).toBeTruthy();

  screen.getByRole("combobox", { name: /^Timezone/ }).focus();
  await user.keyboard("{Enter}");
  await screen.findByRole("listbox");
  await user.keyboard("eur{Backspace}");
  expect(block(ANTHROPIC)).toBeTruthy();
  await user.keyboard("{Escape}");

  await user.click(button("Discard"));
  await screen.findByRole("alertdialog");
  await user.keyboard("{Backspace}");
  expect(block(ANTHROPIC)).toBeTruthy();
  await user.click(button("Cancel"));

  block(ANTHROPIC).focus();
  await user.keyboard("{Delete}");
  await waitFor(() => expect(screen.queryByTestId(`rf__node-${ANTHROPIC}`)).toBeNull());
  expect(block(CLAUDE).textContent).toContain("grants nothing");
});

test("a refused policy names the block until the next edit and keeps the edits", async () => {
  const { user } = open();
  await rename(user, "Developers");
  refuse = () => invalid("a model can be linked only to its own provider", CLAUDE);
  await user.click(button("Save"));
  expect((await screen.findByRole("alert")).textContent).toContain("its own provider");
  expect(block(CLAUDE).textContent).toContain("refused by the server");
  expect(block(GROUP).textContent).not.toContain("refused");
  panel("claude-sonnet-4-5");
  await rename(user, "Engineers");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(block(CLAUDE).textContent).not.toContain("refused");

  // A local refusal on Save drops an earlier server refusal banner.
  await user.click(button("Save"));
  expect((await screen.findByRole("alert")).textContent).toContain("its own provider");
  await openBlock(user, GROUP);
  const rpm = panel("engineering").getByRole<HTMLInputElement>("spinbutton", {
    name: "Requests per minute, value",
  });
  await user.clear(rpm);
  await user.type(rpm, "2.5");
  await user.click(button("Save"));
  expect(puts).toHaveLength(2);
  expect(screen.queryByText(/its own provider/)).toBeNull();
});

test.each([
  ["Overwrite", "Mine", { name: "Mine", version: 9, sort: 5 }],
  ["Reload", "Theirs", undefined],
  ["Keep editing", "Mine", undefined],
])("someone else saved first: %s", async (choice, name, sent) => {
  const { user } = open();
  await rename(user, "Mine");
  stored = [{ ...engineering, name: "Theirs", version: 9, sort: 5 }, night];
  await user.click(button("Save"));
  await user.click(await screen.findByRole("button", { name: choice }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  await screen.findByRole("heading", { level: 1, name });
  await waitFor(() => expect(puts).toHaveLength(sent ? 2 : 1));
  if (sent) expect(puts[1]).toMatchObject(sent);
  const isDirty = choice === "Keep editing";
  await waitFor(() => expect(screen.queryByText("unsaved changes") !== null).toBe(isDirty));
});

test("Save keeps the focus while it runs, runs once, and gets it back from the question", async () => {
  const { user } = open();
  await rename(user, "Mine");
  stored = [{ ...engineering, version: 9 }, night];
  const { promise, resolve } = Promise.withResolvers<void>();
  hold = promise;
  const save = button("Save");
  save.focus();
  await user.keyboard("{Enter}{Enter}");
  // A browser takes the focus from a disabled button; jsdom does not.
  expect(save).toMatchObject({ disabled: false, ariaDisabled: "true" });
  expect(puts).toHaveLength(1);
  resolve();
  (await screen.findByRole("button", { name: "Keep editing" })).focus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(document.activeElement).toBe(save));
  expect(save.ariaDisabled).toBe("false");
});

test.each([
  ["policies", "list"],
  ["policies", "editor"],
  ["models", "editor"],
])("a failed refresh of the %s shows above the %s, which keeps its edits", async (list, page) => {
  const isList = page === "list";
  const { user } = open(isList ? "/admin/policies" : undefined);
  await screen.findByRole("heading", { level: 1, name: isList ? "Policies" : "Engineering" });
  if (!isList) await rename(user, "Mine");
  failing = list;
  await queryClient.invalidateQueries();
  expect((await screen.findByRole("alert")).textContent).toContain("is not current");
  failing = undefined;
  await user.click(button("Try again"));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  await screen.findByRole("heading", { level: 1, name: isList ? "Policies" : "Mine" });
});

test("a newer version replaces the shown one only while there are no edits", async () => {
  const { user } = open();
  await screen.findByRole("heading", { name: "Engineering" });
  stored = [{ ...engineering, name: "Second", version: 4 }, night];
  await queryClient.invalidateQueries();
  await screen.findByRole("heading", { name: "Second" });

  // Refused text as the only edit also prevents a newer version from replacing the draft.
  await openBlock(user, GROUP);
  const rpm = () =>
    panel("engineering").getByRole<HTMLInputElement>("spinbutton", {
      name: "Requests per minute, value",
    });
  await user.clear(rpm());
  await user.type(rpm(), "2.5");
  const third = structuredClone({ ...engineering, name: "Third", version: 5 });
  third.blocks[0]!.settings.rpm = null;
  stored = [third, night];
  await queryClient.invalidateQueries();
  await waitFor(() =>
    expect(queryClient.getQueryData<Policy[]>(["admin/policies"])?.[0]?.version).toBe(5),
  );
  expect(rpm().value).toBe("2.5");

  await rename(user, "Mine");
  await user.clear(rpm());
  await user.type(rpm(), "60");
  await user.click(button("Save"));
  await screen.findByText("Someone else changed this policy");
  expect(puts).toMatchObject([{ name: "Mine", version: 4 }]);
});

test("Discard goes back to the saved policy", async () => {
  const { user } = open();
  await rename(user, "Mine");
  await user.click(button("Discard"));
  await user.click(await screen.findByRole("button", { name: "Discard changes" }));
  await screen.findByRole("heading", { level: 1, name: "Engineering" });
  expect(screen.queryByText("unsaved changes")).toBeNull();
  expect(puts).toEqual([]);
});

test("leaving asks only when edits would be lost", async () => {
  const { router, user } = open();
  /** Whether the browser may close or reload the page without a question. */
  const unload = () => window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
  await rename(user, "Mine");
  expect(unload()).toBe(false);
  await router.navigate("/");
  await user.click(await screen.findByRole("button", { name: "Keep editing" }));
  expect(screen.getByLabelText<HTMLInputElement>("Name").value).toBe("Mine");
  await rename(user, "Engineering");
  expect(unload()).toBe(true);
  await router.navigate("/");
  expect(await screen.findByText("Overview")).toBeTruthy();
});

test("leaving anyway drops the edits", async () => {
  const { router, user } = open();
  await rename(user, "Mine");
  await router.navigate("/");
  await user.click(await screen.findByRole("button", { name: "Leave" }));
  expect(await screen.findByText("Overview")).toBeTruthy();
  expect(puts).toEqual([]);
});

test("a new policy comes last and opens; a refused one keeps the form", async () => {
  stored = [engineering, { ...night, sort: 5 }];
  const { user } = open("/admin/policies");
  await user.click(await screen.findByRole("button", { name: "New policy" }));
  await user.type(screen.getByLabelText("Name"), " Weekend ");
  await choose(user, screen.getByRole("combobox", { name: "Timezone" }), "Asia/Tokyo");
  refuse = () => ({ ...invalid("The name is taken.", ""), code: "name_taken" });
  await user.click(button("Create policy"));
  expect((await screen.findByRole("alert")).textContent).toBe("The name is taken.");

  refuse = undefined;
  const { promise, resolve } = Promise.withResolvers<void>();
  hold = promise;
  await user.click(button("Create policy"));
  await user.keyboard("{Escape}");
  expect(screen.getByRole("dialog", { name: "New policy" })).toBeTruthy();
  resolve();
  await screen.findByRole("heading", { level: 1, name: "Weekend" });
  await screen.findByRole("region", { name: "Policy editor" });
  expect(posts).toHaveLength(2);
  expect(posts[1]).toEqual({
    name: "Weekend",
    timezone: "Asia/Tokyo",
    enabled: true,
    sort: 6,
    blocks: [],
    edges: [],
  });
});

test("a policy that is created after its page was left does not lead back to it", async () => {
  const { router, user } = open("/admin/policies");
  await user.click(await screen.findByRole("button", { name: "New policy" }));
  await user.type(screen.getByLabelText("Name"), "Late");
  const { promise, resolve } = Promise.withResolvers<void>();
  hold = promise;
  await user.click(button("Create policy"));
  await act(() => router.navigate("/"));
  resolve();
  await waitFor(() => expect(stored.map(({ name }) => name)).toContain("Late"));
  await waitFor(() => expect(queryClient.isMutating()).toBe(0));
  await act(async () => {});
  expect(router.state.location.pathname).toBe("/");
});

test("a policy is deleted only after a confirmation", async () => {
  const { user } = open("/admin/policies");
  await user.click(await screen.findByRole("button", { name: "Delete Night batch" }));
  await user.click(await screen.findByRole("button", { name: "Cancel" }));
  expect(deletes).toEqual([]);
  await user.click(button("Delete Night batch"));
  await user.click(await screen.findByRole("button", { name: "Delete policy" }));
  await waitFor(() => expect(screen.queryByText("Night batch")).toBeNull());
  expect(deletes).toEqual([`policies/${night.id}`]);
});

test("moving a policy numbers all of them, enabling changes one", async () => {
  // Equal numbers can come from two admins who created a policy at the same time.
  const third = { ...night, id: "third", name: "Weekend", sort: 1 };
  stored = [night, third, engineering];
  const { user } = open("/admin/policies");
  const names = () => screen.getAllByRole("link").map((link) => link.textContent);
  await screen.findByText("Engineering");
  expect(names()).toEqual(["Engineering", "Night batch", "Weekend"]);
  await user.click(button("Move Weekend up"));
  await waitFor(() => expect(names()).toEqual(["Engineering", "Weekend", "Night batch"]));
  expect(puts.map(({ id, sort }) => [id, sort])).toEqual([[night.id, 2]]);

  await user.click(screen.getByRole("switch", { name: "Night batch enabled" }));
  await waitFor(() => expect(puts).toHaveLength(2));
  expect(puts[1]).toMatchObject({ id: night.id, enabled: false, sort: 2, edges: night.edges });
});

test("what the service assigns is offered and marked; only the withdrawn grants nothing", async () => {
  assigned = golden.assigned_providers;
  const [group, provider, claude] = engineering.blocks as [Block, Block, Block];
  const global = (name: string) => assigned.find((p) => p.name === name)!.id;
  const offer = (id: string, provider_id: number, all_models = true): Block => ({
    ...provider,
    id,
    kind: "provider",
    provider_id,
    settings: { ...provider.settings, all_models },
  });
  const local = golden.providers.find(({ name }) => name === "local")!.id;
  const opus: Block = { ...claude, id: "opus", kind: "model", model_id: 8 };
  const blocks = [
    group,
    offer("kept", global("anthropic")),
    opus,
    offer("gone", global("mistral")),
    offer("own", local),
    offer("free", global("openai")),
  ];
  const edges = [
    { from: group.id, to: "kept" },
    { from: "kept", to: "opus" },
    { from: group.id, to: "gone" },
  ];
  stored = [{ ...engineering, blocks, edges }];
  const { user } = open();

  await openBlock(user, "gone");
  const warning = panel("mistral").getByText("Grants nothing.").parentElement!;
  expect(warning.textContent).toBe("Grants nothing. No longer assigned to your organization.");
  expect(block("kept").textContent).not.toContain("grants nothing");

  const offered = screen.getAllByRole("option").map((option) => option.textContent!);
  expect(offered).toEqual(
    expect.arrayContaining([
      "openaifrom your service",
      "gpt-5-minifrom your service",
      "claude-opus-4-5from your service",
      "local",
    ]),
  );
  // The global one of this name is hidden by the organization's own.
  expect(offered.filter((name) => name.startsWith("qwen3-coder"))).toEqual(["qwen3-coder"]);
  expect(offered.filter((name) => name.startsWith("mistral"))).toEqual([]);

  for (const [id, marked] of [["kept", true], ["opus", true], ["own", false]] as const) {
    expect(block(id).textContent!.includes("from your service"), id).toBe(marked);
  }

  await openBlock(user, group.id);
  const settings = panel("engineering");
  expect(settings.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    "anthropicfrom your service",
    "mistralfrom your service",
  ]);
  const removers = settings.getAllByRole("button", { name: /^Remove link to/ });
  expect(removers.map((button) => button.getAttribute("aria-label"))).toEqual([
    "Remove link to anthropic from your service",
    "Remove link to mistral from your service",
  ]);
  settings.getByRole("button", { name: "Add link" }).focus();
  await user.keyboard("{Enter}");
  const items = await screen.findAllByRole("menuitem");
  expect(items.map((item) => item.textContent)).toEqual(["local", "openaifrom your service"]);
});
