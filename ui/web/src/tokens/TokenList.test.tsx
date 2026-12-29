// @vitest-environment jsdom
import type { ProviderToken, TokenCheck } from "@gatekeeper/shared/api";
import "@gatekeeper/shared/jsdom-stubs";
import { toast, Toaster } from "@gatekeeper/shared/components/toast";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

import { queryClient } from "../api/query";
import { Models } from "../pages/user/Models";
import { TokenList } from "./TokenList";

afterEach(() => {
  cleanup();
  queryClient.clear();
  // Sonner keeps them beyond the component that shows them.
  toast.dismiss();
  vi.unstubAllGlobals();
});

const missing: ProviderToken = { provider_id: 1, provider: "openai", has_access: true, set_at: null };
const stored: ProviderToken = { ...missing, set_at: new Date(2026, 11, 28, 12).getTime() };

type Server = {
  outcome?: TokenCheck["outcome"];
  /** What a PUT is refused with. */
  refuse?: string;
  /** What a check is refused with. */
  limit?: string;
  /** The list cannot be read again after a change. */
  once?: boolean;
  /** Holds back the list of models after a change. */
  models?: Promise<void>;
  /** Holds back the answer to a PUT. */
  put?: Promise<void>;
};

/** Keeps the one row like the server; returns what is written to it. */
function serve(row: ProviderToken | null, server: Server = {}) {
  const { outcome = "accepted", refuse, limit, once, models, put } = server;
  let rows = row ? [row] : [];
  const sent: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "GET") {
      if (url.endsWith("models")) {
        if (sent.length > 0) await models;
        return Response.json([]);
      }
      if (once && sent.length > 0) return Response.json({}, { status: 400 });
      return Response.json(rows);
    }
    sent.push([init.method, url.split("/api/")[1], init.body].filter(Boolean).join(" "));
    if (init.method === "POST") {
      return limit
        ? Response.json({ error: { message: limit } }, { status: 429 })
        : Response.json({ outcome });
    }
    if (init.method === "PUT") await put;
    if (init.method === "PUT" && refuse) {
      return Response.json({ error: { message: refuse } }, { status: 400 });
    }
    const set_at = init.method === "PUT" ? stored.set_at : null;
    rows = rows.map((token) => ({ ...token, set_at }));
    return init.method === "PUT"
      ? Response.json(rows[0])
      : new Response(null, { status: 204 });
  });
  return sent;
}

function gate() {
  let open!: () => void;
  const wait = new Promise<void>((resolve) => (open = resolve));
  return { open, wait };
}

const show = (node = <TokenList base="me" own />) =>
  render(
    <QueryClientProvider client={queryClient}>
      {node}
      <Toaster />
    </QueryClientProvider>,
  );

const field = () => screen.queryByLabelText<HTMLInputElement>("Token for openai");
const button = (name: string) => screen.getByRole("button", { name });
// The toasts are list items too.
const row = () => screen.getByText("openai", { selector: "span" }).closest("li");
/** What mutations still hold of what they sent. */
const kept = () =>
  JSON.stringify(queryClient.getMutationCache().getAll().map((m) => m.state.variables));

const NEEDS =
  "openai needs your own token. Until you set it, its models are not listed and requests to it are refused.";
const NO_ACCESS = "No policy gives access to this provider now.";

const LIMIT = "Too many changes. Try again in a minute.";

test.each<[Server, string, string]>([
  [{ outcome: "accepted" }, "openai accepts the token", "success"],
  [{ outcome: "refused" }, "openai refuses the token", "error"],
  [{ outcome: "unknown" }, "openai did not say whether it accepts the token", "warning"],
  [{ limit: LIMIT }, `openai: ${LIMIT}`, "error"],
])("a saved token is checked at once and forgotten: %o", async (server, said, type) => {
  const sent = serve(missing, server);
  const user = userEvent.setup();
  show();

  await screen.findByText("token missing");
  screen.getByText(NEEDS);
  expect(screen.queryByText(NO_ACCESS)).toBeNull();
  expect([field()!.type, field()!.autocomplete]).toEqual(["password", "new-password"]);
  await user.type(field()!, "  sk-alice ");
  await user.click(button("Save the token for openai"));

  const toasted = (await screen.findByText(said)).closest<HTMLElement>("[data-type]");
  expect(toasted?.dataset.type).toBe(type);
  expect(sent).toEqual(['PUT me/tokens/1 {"token":"sk-alice"}', "POST me/tokens/1/check"]);
  await screen.findByText("Set Dec 28, 2026");
  expect(field()).toBeNull();
  expect(screen.queryByText("token missing")).toBeNull();
  await waitFor(() => expect(document.activeElement).toBe(row()));
  await waitFor(() => expect(kept()).not.toContain("sk-alice"));
});

test("a save that ends late leaves the field opened meanwhile, and the focus in it", async () => {
  const models = gate();
  const sent = serve(missing, { models: models.wait });
  const user = userEvent.setup();
  show(<Models />);

  await user.type(await screen.findByLabelText("Token for openai"), "sk-typo{Enter}");
  await user.click(await screen.findByRole("button", { name: "Replace the token for openai" }));
  await user.type(field()!, "sk-right");
  models.open();

  await screen.findByText("openai accepts the token");
  expect(sent).toContain("POST me/tokens/1/check");
  expect(field()!.value).toBe("sk-right");
  expect(document.activeElement).toBe(field());
});

test("the focus that a late save brings back does not scroll the page", async () => {
  const models = gate();
  serve(missing, { models: models.wait });
  const user = userEvent.setup();
  show(<Models />);

  await user.type(await screen.findByLabelText("Token for openai"), "sk-alice{Enter}");
  await screen.findByText("Set Dec 28, 2026");
  const focus = vi.spyOn(row()!, "focus");
  models.open();

  await waitFor(() => expect(focus.mock.calls).toEqual([[{ preventScroll: true }]]));
});

test("a replacement cannot be cancelled while it is saved, so its refusal is seen", async () => {
  const put = gate();
  serve(stored, { put: put.wait, refuse: LIMIT });
  const user = userEvent.setup();
  show();

  await user.click(await screen.findByRole("button", { name: "Replace the token for openai" }));
  await user.type(field()!, "sk-new{Enter}");
  await waitFor(() => expect(button("Cancel").hasAttribute("disabled")).toBe(true));
  put.open();

  expect((await screen.findByRole("alert")).textContent).toBe(LIMIT);
  expect(button("Cancel").hasAttribute("disabled")).toBe(false);
});

test("a token removed elsewhere while it is replaced leaves nothing to cancel", async () => {
  serve(stored);
  const user = userEvent.setup();
  show();

  await user.click(await screen.findByRole("button", { name: "Replace the token for openai" }));
  // Another window removes it, and the list is read again.
  await fetch("/api/me/tokens/1", { method: "DELETE" });
  await queryClient.invalidateQueries();

  await screen.findByText("token missing");
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
});

test("the field is emptied also when the list cannot be read again", async () => {
  serve(missing, { once: true });
  const user = userEvent.setup();
  show();

  await user.type(await screen.findByLabelText("Token for openai"), "sk-alice{Enter}");

  await screen.findByRole("alert");
  await waitFor(() => expect(field()!.value).toBe(""));
  await waitFor(() => expect(kept()).not.toContain("sk-alice"));
});

test("a refused token stays in the field with the server's message, unchecked", async () => {
  const message = "A key or token is empty, too long or has characters that cannot be sent.";
  const sent = serve(missing, { refuse: message });
  const user = userEvent.setup();
  show();

  await user.type(await screen.findByLabelText("Token for openai"), "sk-bad{Enter}");

  expect((await screen.findByRole("alert")).textContent).toBe(message);
  expect(field()!.value).toBe("sk-bad");
  expect(field()!.getAttribute("aria-invalid")).toBe("true");
  expect(sent).toEqual(['PUT me/tokens/1 {"token":"sk-bad"}']);
});

test("a stored token is checked, replaced, or removed after asking", async () => {
  const sent = serve(stored);
  const user = userEvent.setup();
  show();

  await screen.findByText("Set Dec 28, 2026");
  expect(field()).toBeNull();
  expect(screen.queryByText(NEEDS)).toBeNull();
  await user.click(button("Check the token for openai"));
  await screen.findByText("openai accepts the token");

  await user.click(button("Replace the token for openai"));
  expect(document.activeElement).toBe(field());
  await user.type(field()!, "sk-dropped");
  await user.click(button("Cancel"));
  expect(field()).toBeNull();
  expect(document.activeElement).toBe(row());
  await user.click(button("Replace the token for openai"));
  expect(field()!.value).toBe("");
  await user.type(field()!, "sk-new{Enter}");
  await waitFor(() => expect(field()).toBeNull());
  expect(document.activeElement).toBe(row());
  await waitFor(() =>
    expect(sent).toEqual([
      "POST me/tokens/1/check",
      'PUT me/tokens/1 {"token":"sk-new"}',
      "POST me/tokens/1/check",
    ]),
  );

  sent.length = 0;
  await user.click(button("Remove the token for openai"));
  screen.getByText("Requests to openai are refused until a new token is set.");
  expect(sent).toEqual([]);
  await user.click(button("Remove token"));
  await screen.findByText("token missing");
  expect(sent).toEqual(["DELETE me/tokens/1"]);
  expect(field()!.value).toBe("");
  await waitFor(() => expect(document.activeElement).toBe(row()));
});

test("another user's list is a section of the same rows, without the words to oneself", async () => {
  serve({ ...missing, has_access: false });
  show(<TokenList base="admin/users/2" own={false} />);

  await screen.findByText(NO_ACCESS);
  screen.getByRole("heading", { level: 3, name: "Provider tokens" });
  screen.getByText("token missing");
  expect(screen.queryByText(NEEDS)).toBeNull();
});

test("without a provider that wants a token there is nothing, not even a heading", async () => {
  serve(null);
  const { container } = show();
  await waitFor(() => expect(queryClient.getQueryState(["me/tokens"])?.status).toBe("success"));
  expect(container.querySelector("section:not([aria-label])")).toBeNull();
  expect(screen.queryByText("Provider tokens")).toBeNull();
});
