// @vitest-environment jsdom
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { queryClient } from "../../api/query";
import { Groups } from "./Groups";
import { Providers } from "./Providers";
import { Users } from "./Users";
import { EndpointDialog } from "./providers/EndpointDialog";
import { ModelDialog } from "./providers/ModelDialog";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const show = (node: ReactNode) =>
  render(<QueryClientProvider client={queryClient}>{node}</QueryClientProvider>);

test("publishing again after refused prices makes no second model", async () => {
  const sent: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const { published } = JSON.parse(init.body as string);
    sent.push(`${init.method} ${url.split("/api/")[1]} ${published}`);
    if (sent.length !== 2) return Response.json({ ...golden.models[0], id: 77 });
    const error = { message: "This price is too large", model_id: 77, endpoint_id: 1 };
    return Response.json({ error }, { status: 400 });
  });
  const close = vi.fn();
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ upstream: "gpt-5" }}
      models={golden.models}
      prices={golden.prices}
      onClose={close}
    />,
  );
  const user = userEvent.setup();

  await user.click(screen.getByRole("button", { name: "Publish" }));
  // The refused endpoint is named: the form holds the prices of several.
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toBe("openai: This price is too large");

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

test("a long upstream name leaves a display name that the server takes", () => {
  // 200 characters, each two UTF-16 units: cutting by units would leave 50, or half of one.
  const upstream = "\u{1f999}".repeat(200);
  show(
    <ModelDialog
      provider={golden.providers[0]!}
      target={{ upstream }}
      models={golden.models}
      prices={golden.prices}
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
  const provider = golden.providers[0]!;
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

test("a new provider's endpoint dialog leaves the focus where the naming one was opened", async () => {
  const created = { ...golden.providers[0]!, id: 9, name: "lab", endpoints: [] };
  let providers = golden.providers;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "POST") {
      providers = [...providers, created];
      return Response.json(created);
    }
    if (url.endsWith("providers")) return Response.json(providers);
    return Response.json(url.endsWith("models") ? golden.models : golden.prices);
  });
  show(<Providers />);
  const user = userEvent.setup();
  const opener = await screen.findByRole("button", { name: "New provider" });

  await user.click(opener);
  await user.keyboard("lab{Enter}");
  await screen.findByRole("dialog", { name: "New endpoint of lab" });
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));
});

test("deleting a key from the open user sheet keeps the focus in the sheet", async () => {
  let keys = golden.user_keys;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "DELETE") {
      keys = keys.slice(1);
      return new Response(null, { status: 204 });
    }
    if (url.endsWith("keys")) return Response.json(keys);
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
