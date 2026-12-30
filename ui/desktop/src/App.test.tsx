// @vitest-environment jsdom
import "@gatekeeper/shared/jsdom-stubs";
import { Toaster, toast } from "@gatekeeper/shared/components/toast";
import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "./App";
import type {
  Connection,
  InvitePreview,
  PassphraseChange,
  PassphraseStorage,
  Profile,
  TunnelState,
} from "./backend";

const PROFILE: Profile = {
  id: "work",
  name: "Work",
  server_host: "gate.example",
  server_port: 2222,
  host_fingerprint: "SHA512:pinned",
  username: "alice",
  key_path: "/keys/work",
  bind_addr: "127.0.0.1",
  bind_port: 8080,
  is_admin: false,
  connect_on_start: false,
};
const ADMIN: Profile = {
  ...PROFILE,
  id: "admin",
  name: "Work, admin",
  bind_port: 8081,
  is_admin: true,
};
const INVITE: InvitePreview = {
  name: "acme",
  server_host: "gate.example",
  server_port: 2222,
  username: "alice",
  host_fingerprint: "SHA512:invited",
  is_admin: false,
  bind_addr: "127.0.0.1",
  bind_port: 8080,
};

// Whole forms are filled in here; on a loaded machine that takes longer than the default 5 s.
vi.setConfig({ testTimeout: 30_000 });

type Args = Record<string, any>;
type Commands = Record<string, (args: Args) => unknown>;

/**
 * Renders the app over the given commands and returns the calls it makes, without the two reads of
 * every start. The list follows `profiles`.
 */
async function start(commands: Commands, profiles: Profile[] = [], passphrase_needed = false) {
  const calls: [string, Args][] = [];
  const reads: Commands = {
    list_profiles: () =>
      profiles.map((profile): Connection => ({
        profile,
        url: `http://127.0.0.1:${profile.bind_port}/v1`,
        status: { id: profile.id, passphrase_needed, state: "disconnected" },
      })),
    "plugin:autostart|is_enabled": () => false,
  };
  mockIPC(
    (command, args) => {
      const read = reads[command];
      if (!read) calls.push([command, args as Args]);
      return (commands[command] ?? read)?.(args as Args);
    },
    { shouldMockEvents: true },
  );
  render(
    <>
      <App />
      <Toaster />
    </>,
  );
  // Not by role: a passphrase prompt that opens at once hides the page from it.
  await screen.findByText("Add connection");
  return calls;
}

const reject = (kind: string, message: string) => () => Promise.reject({ kind, message });
const status = (state: TunnelState, passphrase_needed = false, id = "work") =>
  emit("tunnel-status", { id, passphrase_needed, ...state });
const click = (name: string) => userEvent.click(screen.getByRole("button", { name }));

async function choose(item: "Edit" | "Delete") {
  await click("More for Work");
  await userEvent.click(await screen.findByRole("menuitem", { name: item }));
}

async function pasteInvite() {
  await click("Add connection");
  await userEvent.click(screen.getByLabelText("Invite"));
  await userEvent.paste("gk1_something");
}

afterEach(() => {
  cleanup();
  clearMocks();
  // Otherwise the next `Toaster` shows them again.
  toast.dismiss();
});

test("a valid invite shows whom it connects to, and joins with the choices", async () => {
  const calls = await start({ preview_invite: () => INVITE, join: () => false });
  await pasteInvite();
  await screen.findByText("gate.example:2222");
  screen.getByText("alice");
  screen.getByText("SHA512:invited");

  await userEvent.type(screen.getByLabelText("New passphrase (optional)"), "secret");
  await userEvent.type(screen.getByLabelText("Repeat the passphrase"), "secrex");
  await click("Join and connect");
  await screen.findByText("The two passphrases are different.");
  expect(calls.map(([command]) => command)).toEqual(["preview_invite"]);

  await userEvent.type(screen.getByLabelText("Repeat the passphrase"), "{Backspace}t");
  await userEvent.click(screen.getByLabelText(/Remember it/));
  await click("Join and connect");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await screen.findByText("The passphrase was not remembered");
  expect(calls.at(-1)).toEqual([
    "join",
    {
      connection: {
        invite: "gk1_something",
        name: "acme",
        passphrase: "secret",
        remember: true,
        bind_addr: "127.0.0.1",
        bind_port: 8080,
        address_confirmed: false,
      },
    },
  ]);
});

test("a bad invite shows why, and no further questions", async () => {
  await start({ preview_invite: reject("other", "the invite is damaged or incomplete") });
  await pasteInvite();
  expect((await screen.findByRole("alert")).textContent).toBe(
    "The invite is damaged or incomplete.",
  );
  expect(screen.queryByLabelText("Local address")).toBeNull();
});

test("an admin invite gets a name of its own, needs a passphrase and never remembers it", async () => {
  await start({ preview_invite: () => ({ ...INVITE, name: "acme-admin", is_admin: true }) });
  await pasteInvite();
  const passphrase = await screen.findByLabelText<HTMLInputElement>("New passphrase");
  expect(screen.getByLabelText<HTMLInputElement>("Name").value).toBe("acme-admin");
  expect(passphrase.required).toBe(true);
  await userEvent.type(passphrase, "secret");
  expect(screen.queryByLabelText(/Remember it/)).toBeNull();
});

test.each<[string, () => unknown, string, string]>([
  [
    "while the invite is read",
    () => new Promise(() => {}),
    "gk1_something",
    "Wait until the invite is read.",
  ],
  ["after a bad invite", reject("other", "damaged"), "gk1_x", "Paste a valid invite first."],
  ["for a blank invite", () => INVITE, " ", "Paste a valid invite first."],
])("Enter %s says so", async (_, preview_invite, text, message) => {
  await start({ preview_invite });
  await click("Add connection");
  await userEvent.click(screen.getByLabelText("Invite"));
  await userEvent.paste(text);
  await userEvent.keyboard("{Enter}");
  await screen.findByText(message);
});

test("a different host key while joining is a security warning", async () => {
  await start({
    preview_invite: () => INVITE,
    join: reject("host_key_mismatch", "the server's host key is not the one from the invite"),
  });
  await pasteInvite();
  await screen.findByText("SHA512:invited");
  await click("Join and connect");
  expect((await screen.findByRole("alert")).textContent).toMatch(/^Security warning/);
});

test("an address others can reach is sent as confirmed only after the question", async () => {
  const calls = await start(
    {
      passphrase_storage: () => "asked",
      save_profile: ({ profile }) =>
        profile.address_confirmed
          ? undefined
          : reject("address_unconfirmed", "Anyone who can reach this address can use your models.")(),
    },
    [PROFILE],
  );
  await choose("Edit");
  const address = screen.getByLabelText("Local address");
  await userEvent.clear(address);
  await userEvent.type(address, "0.0.0.0");
  await click("Save");
  await screen.findByText("Anyone who can reach this address can use your models.");

  await userEvent.click(screen.getByLabelText("Use 0.0.0.0 anyway"));
  await userEvent.type(address, "1");
  expect(screen.queryByLabelText(/anyway/), "another address is another question").toBeNull();
  await click("Save");
  await userEvent.click(await screen.findByLabelText("Use 0.0.0.01 anyway"));
  await click("Save");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const saves = calls.filter(([command]) => command === "save_profile");
  expect(saves.map(([, args]) => args.profile.address_confirmed)).toEqual([false, false, true]);
  expect(saves.at(-1)?.[1].passphrase).toEqual({ action: "keep" });
});

test.each<[string, PassphraseStorage, boolean, RegExp[], PassphraseChange, boolean]>([
  [
    "remembers a passphrase",
    "asked",
    false,
    [/Connect when/, /Remember/],
    { action: "remember", passphrase: "secret" },
    true,
  ],
  [
    "forgets a remembered one",
    "remembered",
    true,
    [/Connect when/, /Remember/],
    { action: "forget" },
    false,
  ],
  ["leaves a remembered one", "remembered", true, [], { action: "keep" }, true],
])("Edit %s", async (_, storage, connectedOnStart, switches, passphrase, connectsOnStart) => {
  const calls = await start({ passphrase_storage: () => storage }, [
    { ...PROFILE, connect_on_start: connectedOnStart },
  ]);
  await choose("Edit");
  await screen.findByRole("switch", { name: /Remember/ });
  for (const name of switches) await userEvent.click(screen.getByRole("switch", { name }));
  if (passphrase.action === "remember") {
    await userEvent.type(screen.getByLabelText("Passphrase of the key"), passphrase.passphrase);
  }
  await click("Save");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const [command, args] = calls.at(-1)!;
  expect(command).toBe("save_profile");
  expect(args.passphrase).toEqual(passphrase);
  expect(args.profile.connect_on_start).toBe(connectsOnStart);
});

test("Delete removes the connection, and its waiting prompt does not block the next", async () => {
  const profiles = [PROFILE, ADMIN];
  const calls = await start({ delete_profile: () => void profiles.shift() }, profiles);
  await choose("Delete");
  await status({ state: "disconnected" }, true); // Connect in the tray.
  await click("Delete connection");
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(calls).toEqual([["delete_profile", { id: "work" }]]);
  expect(screen.queryByRole("heading", { name: "Work" })).toBeNull();
  // Its card and the button that asked are gone.
  await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("main")));

  await status({ state: "disconnected" }, true, "admin");
  await screen.findByRole("dialog", { name: "Unlock Work, admin" });
});

test("a delete that fails after removing the connection drops its card and says why", async () => {
  const profiles = [PROFILE];
  await start(
    {
      delete_profile: () => {
        profiles.shift();
        return reject("other", "the key file could not be removed")();
      },
    },
    profiles,
  );
  await choose("Delete");
  await click("Delete connection");
  await screen.findByText("The key file could not be removed.");
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(screen.queryByRole("heading", { name: "Work" })).toBeNull();
});

test("connections that already need a passphrase at start are asked one after another", async () => {
  await start({}, [ADMIN, PROFILE], true);
  const first = await screen.findByRole("dialog", { name: "Unlock Work, admin" });
  expect(within(first).queryByLabelText(/Remember it/)).toBeNull();
  await userEvent.keyboard("{Escape}");
  const second = await screen.findByRole("dialog", { name: "Unlock Work" });
  within(second).getByLabelText(/Remember it/);
});

test("a missing passphrase is asked for, and a wrong one can be corrected", async () => {
  const calls = await start(
    {
      connect: async ({ passphrase }) => {
        if (passphrase === "right") return true;
        await status({ state: "connecting" });
        await status({ state: "disconnected" }, true);
        return passphrase === null ? true : reject("other", "the passphrase is wrong")();
      },
    },
    [PROFILE],
  );
  await click("Connect");
  const dialog = await screen.findByRole("dialog");
  const passphrase = within(dialog).getByLabelText("Passphrase");
  await userEvent.type(passphrase, "nope{Enter}");
  await within(dialog).findByText("The passphrase is wrong.");
  await userEvent.clear(passphrase);
  await userEvent.type(passphrase, "right{Enter}");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(calls.map(([, args]) => args.passphrase)).toEqual([null, "nope", "right"]);
});

test.each<[string, TunnelState, RegExp[]]>([
  [
    "a changed host key",
    { state: "failed", cause: "host_key_changed", reason: "the host key is another" },
    [/Security warning/, /impersonating/],
  ],
  [
    "a rejected login",
    { state: "failed", cause: "login_rejected", reason: "the server rejected this key" },
    [/The server rejected this key\./, /Ask your admin/],
  ],
  [
    "a busy port",
    { state: "failed", cause: "port_in_use", reason: "Port 8080 is already in use" },
    [/Port 8080 is already in use\./, /another local port/, /Edit connection/],
  ],
])("%s shows its reason and what to do", async (_, state, expected) => {
  await start({}, [PROFILE]);
  await status(state);
  const { textContent } = await screen.findByRole("alert");
  for (const text of expected) expect(textContent).toMatch(text);
});

test("reconnecting shows the attempt and can be stopped", async () => {
  const calls = await start({}, [PROFILE]);
  await status({ state: "reconnecting", attempt: 3, next_in_ms: 8000 });
  await screen.findByText(/in 8 s, attempt 3/);
  // Announced with the name: several cards change on their own.
  const announced = screen.getAllByRole("status").map((element) => element.textContent);
  expect(announced).toContain("Work: Reconnecting");
  await click("Disconnect");
  expect(calls).toEqual([["disconnect", { id: "work" }]]);
});

test("a double click on Connect does not disconnect again", async () => {
  const calls = await start(
    { connect: async () => status({ state: "connecting" }) },
    [PROFILE],
  );
  // With time between the clicks for the button to change.
  const user = userEvent.setup({ delay: 60 });
  await user.dblClick(screen.getByRole("button", { name: "Connect" }));
  expect(calls.map(([command]) => command)).toEqual(["connect"]);
});

test("each card copies the addresses of its own connection", async () => {
  const calls = await start({}, [PROFILE, ADMIN]);
  await click("Copy agent skill URL of Work, admin");
  await screen.findByText("Agent skill URL copied");
  await click("Copy URL of Work");
  expect(calls).toEqual([
    ["copy_url", { id: "admin", address: "skill" }],
    ["copy_url", { id: "work", address: "api" }],
  ]);
});

test("the switch at the bottom turns start on login on and off", async () => {
  const calls = await start({});
  const toggle = await screen.findByRole<HTMLButtonElement>("switch", { name: /when you log in/ });
  await waitFor(() => expect(toggle.disabled).toBe(false));
  await userEvent.click(toggle);
  await userEvent.click(toggle);
  expect(calls.map(([command]) => command)).toEqual([
    "plugin:autostart|enable",
    "plugin:autostart|disable",
  ]);
  expect(screen.queryByText(/did not say/)).toBeNull();
});

test("a start-on-login setting that cannot be read is explained", async () => {
  await start({ "plugin:autostart|is_enabled": () => Promise.reject("denied") });
  await screen.findByText("The system did not say whether GateKeeper starts on login.");
});
