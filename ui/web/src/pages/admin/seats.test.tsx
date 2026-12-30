// @vitest-environment jsdom
import type { SeatInvite } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { queryClient } from "../../api/query";
import { type Base, ScopeContext } from "../../api/scope";
import { Users } from "./Users";

// Summer time begins and ends here. Stubbed before the date formats are made.
vi.hoisted(() => vi.stubEnv("TZ", "Europe/Berlin"));

/** Days before summer time begins. */
const NOW = Date.parse("2027-03-23T11:00Z");
const INVITE = golden.invite_created.invite;
/** Open: two of its thirty seats are taken and it expires later. */
const CODE: SeatInvite = { ...golden.seat_invites[0]!, expires_at: Date.parse("2027-06-01T12:00Z") };

let asked: string[] = [];
let sent: [string, unknown][] = [];
let codes: SeatInvite[] = [];

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  asked = [];
  sent = [];
  codes = [CODE];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const path = url.split("/api/")[1]!;
    if (init.method === "GET") {
      asked.push(path);
      if (path.endsWith("seat-invites")) return Response.json(codes);
      return Response.json(path.endsWith("groups") ? golden.groups : golden.users);
    }
    const body = init.body === undefined ? undefined : JSON.parse(init.body as string);
    sent.push([`${init.method} ${path}`, body]);
    if (path.endsWith("/close")) {
      codes = codes.map((code) => ({ ...code, closed_at: NOW }));
      return Response.json(codes[0]);
    }
    if (path.endsWith("/users")) return Response.json({ ...golden.users[1], id: 9, ...body });
    return Response.json(golden.invite_created);
  });
});

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function show(base: Base = "admin/") {
  render(
    <QueryClientProvider client={queryClient}>
      <ScopeContext value={base}>
        <Users />
      </ScopeContext>
    </QueryClientProvider>,
  );
  return userEvent.setup();
}

async function invite(user: UserEvent, whom: string) {
  await user.click(await screen.findByRole("button", { name: "Invite people" }));
  await user.click(screen.getByRole("button", { name: whom }));
}

/** The shown text is gone with its dialog. */
async function done(user: UserEvent) {
  await user.click(screen.getByRole("button", { name: "Done" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByText(INVITE)).toBeNull();
}

test("one person gets an account and then an invite", async () => {
  const user = show();
  await invite(user, "One person");
  // The dialog that asked returns the focus in a timer of its own; the form must keep it.
  const { promise, resolve } = Promise.withResolvers<unknown>();
  setTimeout(resolve);
  await promise;
  expect(document.activeElement).toBe(screen.getByLabelText("Username"));
  await user.type(screen.getByLabelText("Username"), "dana");
  await user.click(screen.getByRole("button", { name: "Create user and invite" }));

  const shown = await screen.findByRole("dialog", { name: "Invite for dana" });
  await within(shown).findByText(INVITE);
  expect(sent).toEqual([
    ["POST admin/users", { username: "dana", display_name: "", group_ids: [], ends_at: null }],
    ["POST admin/users/9/invites", { is_admin: false }],
  ]);
  await done(user);
});

test.each([
  {
    case: "as proposed: 7 days, across the change to summer time",
    seats: undefined,
    days: {},
    group: undefined,
    body: { seats: 10, expires_at: "2027-03-30T21:59:59.999Z", access_ends_at: null, group_ids: [] },
    until: "Mar 30, 2027, 23:59",
    uses: "Works for 10 people",
  },
  {
    case: "everything filled in, access until a day of 25 hours",
    seats: "20",
    days: { "Valid until": "2027-04-09", "Access ends": "2027-10-31" },
    group: "engineering",
    body: {
      seats: 20,
      expires_at: "2027-04-09T21:59:59.999Z",
      access_ends_at: "2027-10-31T22:59:59.999Z",
      group_ids: [1],
    },
    until: "Apr 9, 2027, 23:59",
    uses: "Works for 20 people",
  },
  {
    case: "a single seat",
    seats: "1",
    days: {},
    group: undefined,
    body: { seats: 1, expires_at: "2027-03-30T21:59:59.999Z", access_ends_at: null, group_ids: [] },
    until: "Mar 30, 2027, 23:59",
    uses: "Works for one person",
  },
  {
    case: "access that ends before the expiry shortens the code",
    seats: undefined,
    days: { "Access ends": "2027-03-24" },
    group: undefined,
    body: {
      seats: 10,
      expires_at: "2027-03-24T22:59:59.999Z",
      access_ends_at: "2027-03-24T22:59:59.999Z",
      group_ids: [],
    },
    until: "Mar 24, 2027, 23:59",
    uses: "Works for 10 people",
  },
  {
    case: "an access end that has passed is left for the server to refuse",
    seats: undefined,
    days: { "Access ends": "2027-03-22" },
    group: undefined,
    body: {
      seats: 10,
      expires_at: "2027-03-30T21:59:59.999Z",
      access_ends_at: "2027-03-22T22:59:59.999Z",
      group_ids: [],
    },
    until: "Mar 30, 2027, 23:59",
    uses: "Works for 10 people",
  },
])("several people get one code: $case", async ({ seats, days, group, body, until, uses }) => {
  const user = show();
  await invite(user, "Several people (seats)");
  if (seats) fireEvent.change(screen.getByLabelText("How many people"), { target: { value: seats } });
  for (const [label, value] of Object.entries(days)) {
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
  }
  if (group) await user.click(screen.getByRole("checkbox", { name: group }));
  expect(screen.getByText(`People can join until ${until}.`)).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Create seat code" }));

  const shown = await screen.findByRole("dialog", { name: "Seat code" });
  expect(within(shown).getByText(INVITE)).toBeTruthy();
  expect(shown.textContent).toContain(`${uses}, until `);
  expect(shown.textContent).toContain("If it gets lost, close it under Seat codes and create a new one.");
  expect(sent).toEqual([
    [
      "POST admin/seat-invites",
      {
        ...body,
        expires_at: Date.parse(body.expires_at),
        access_ends_at: body.access_ends_at && Date.parse(body.access_ends_at),
      },
    ],
  ]);
  await done(user);
});

test("the form says what the groups are for, and what it means to choose none", async () => {
  const user = show();
  await invite(user, "Several people (seats)");
  const none = /Without a group they can use no model until you add them to one or to a policy\./;
  screen.getByRole("group", { name: "Groups", description: none });

  await user.click(screen.getByRole("checkbox", { name: "engineering" }));
  expect(screen.queryByRole("group", { name: "Groups", description: none })).toBeNull();
  screen.getByRole("group", {
    name: "Groups",
    description: /^Groups decide which models people may use\.$/,
  });
});

test.each(["1e2", ""])("a number of people that is none is not sent: %o", async (typed) => {
  const user = show();
  await invite(user, "Several people (seats)");
  const seats = screen.getByLabelText("How many people");
  const create = () => user.click(screen.getByRole("button", { name: "Create seat code" }));

  fireEvent.change(seats, { target: { value: typed } });
  await create();
  expect(sent).toEqual([]);

  fireEvent.change(seats, { target: { value: "100" } });
  await create();
  await screen.findByRole("dialog", { name: "Seat code" });
  expect(sent).toMatchObject([["POST admin/seat-invites", { seats: 100 }]]);
});

/** The row of the only code. */
const codeRow = async () =>
  (await screen.findByRole("cell", { name: /by alice/ })).closest("tr")!;

test("a code lists its seats, groups and who joined", async () => {
  show();
  const row = await codeRow();
  const [created, seats, until, groups, joined] = within(row).getAllByRole("cell");
  expect(created!.textContent).toBe("Dec 2, 2026, 01:00by alice");
  expect(seats!.textContent).toBe("2 of 30");
  expect(until!.textContent).toBe("Jun 1, 2027");
  expect(groups!.textContent).toBe("engineering");
  expect(within(joined!).getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    "bob Dec 2, 2026, 11:13",
    "eli Dec 2, 2026, 12:13 · deleted",
  ]);
});

test.each<[string, Partial<SeatInvite>, string | null]>([
  ["a free seat", { used: 29 }, null],
  ["every seat taken", { used: 30 }, "Full"],
  ["its expiry has come", { expires_at: NOW }, "Expired"],
  ["the access it gives has ended", { access_ends_at: NOW }, "Expired"],
  ["closed, although full too", { closed_at: NOW, used: 30 }, "Closed"],
])("a code says why nobody can join with it: %s", async (_, change, says) => {
  codes = [{ ...CODE, ...change }];
  show();
  const row = await codeRow();
  expect(within(row).getAllByRole("cell")[1]!.textContent).toBe(`${codes[0]!.used} of 30${says ?? ""}`);
  expect(within(row).queryByRole("button", { name: /^Close/ }) === null).toBe(says !== null);
});

test("closing a code asks first", async () => {
  const user = show();
  const close = () => user.click(screen.getByRole("button", { name: /^Close the seat code of / }));
  const row = await codeRow();

  await close();
  await user.click(screen.getByRole("button", { name: "Cancel" }));
  expect(sent).toEqual([]);

  await close();
  await user.click(screen.getByRole("button", { name: "Close seat code" }));
  await waitFor(() => expect(within(row).getAllByRole("cell")[1]!.textContent).toBe("2 of 30Closed"));
  expect(sent).toEqual([["POST admin/seat-invites/2/close", undefined]]);
});

test("an open page shows who has joined meanwhile", async () => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  show();
  await act(() => vi.advanceTimersByTimeAsync(100));
  const taken = () => screen.getByRole("cell", { name: /of 30/ }).textContent;
  expect(taken()).toBe("2 of 30");

  codes = [{ ...CODE, used: 3 }];
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(taken()).toBe("3 of 30");
});

test.each<[Base, boolean]>([
  ["admin/", true],
  ["service/tenants/acme/admin/", true],
  ["service/", false],
])("seat codes on %s: %s", async (base, has) => {
  const user = show(base);
  const open = await screen.findByRole("button", { name: has ? "Invite people" : "New service admin" });
  expect(screen.queryByRole("heading", { name: "Seat codes" }) !== null).toBe(has);
  await waitFor(() => expect(asked.includes(`${base}seat-invites`)).toBe(has));

  await user.click(open);
  expect(screen.getByRole("dialog", { name: has ? "Invite people" : "New service admin" })).toBeTruthy();
});
