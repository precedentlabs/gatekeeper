// @vitest-environment jsdom
import type { AuditEvent, AuditKind, Settings } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router";
import { afterEach, expect, test, vi } from "vitest";

import { queryClient } from "../../../api/query";
import { AccessReview } from "../AccessReview";
import { Security } from "../Security";
import { groupWarnings, KINDS, sentence } from "./events";
import { apiParams, filterParams, parseFilters } from "./filters";
import { Log } from "./Log";
import { Retention } from "./Retention";
import { Warnings } from "./Warnings";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const page = (children: ReactNode, address = "/") =>
  render(
    <QueryClientProvider client={queryClient}>
      <MemoryRouter initialEntries={[address]}>{children}</MemoryRouter>
    </QueryClientProvider>,
  );

const event = (kind: string, rest: Partial<AuditEvent> = {}): AuditEvent => ({
  id: 1,
  ts: 0,
  severity: "info",
  kind,
  user_id: null,
  username: null,
  key_fingerprint: null,
  conn_id: null,
  ip: null,
  target: null,
  detail: {},
  count: 1,
  hash: "",
  ...rest,
});

const bob = { username: "bob", ip: "10.0.0.2" };

test("every kind of the fixtures reads as a sentence", () => {
  const expected: Record<AuditKind, string> = {
    "login.accepted": "alice signed in with an admin key from 10.20.0.14",
    "connection.closed":
      "bob disconnected from 10.20.0.31 after 2 h 5 min (14.3 MB received, 2.1 MB sent): the client stopped answering",
    "admin.changed": "alice created admin key “bob-admin”",
    "access.refused": "Refused bob from 10.20.0.31 the model “gpt-5”: not allowed for this user",
    "login.burst": "10 refused sign-ins within 10 minutes from 203.0.113.77",
    "login.refused": "Refused a sign-in as “root” from 203.0.113.77: the key is not registered",
    "login.preauth_dropped":
      "Dropped a connection from 203.0.113.77 before sign-in: too many pending connections from this address",
    "guard.blocked": "Blocked a request by bob from 10.20.0.31: wrong Host header “evil.example”",
    "tunnel.refused": "Refused bob from 10.20.0.31 a tunnel to “10.0.0.11:22”",
    "admin.denied":
      "bob from 10.20.0.31 tried an admin route with an everyday key: “GET /gatekeeper/api/admin/users”",
    "invite.used": "An invite for “bob” was used from 10.20.0.31",
    "invite.created": "alice created an admin invite for “bob”",
    "invite.refused": "Refused the invite for “bob” from 192.0.2.8: already used",
    "audit.purged":
      "Retention removed 412 audit entries, up to #618, dated Dec 28, 2025 to Dec 29, 2025",
  };
  for (const kind of Object.keys(KINDS)) {
    const single = golden.audit_page.events.find((e) => e.kind === kind && e.count === 1);
    expect(single && sentence(single), kind).toBe(expected[kind as AuditKind]);
  }
});

const since = new Date(2026, 11, 28, 14, 2).getTime();

test.each([
  [
    event("login.refused", {
      ip: "10.0.0.2",
      count: 41,
      detail: { reason: "unknown_key", since },
    }),
    "41 more refused sign-ins from 10.0.0.2 since 14:02: the key is not registered",
  ],
  [
    event("access.refused", { ...bob, count: 1, detail: { reason: "rate", since } }),
    "1 more refused model request by bob from 10.0.0.2 since 14:02: requests per minute used up",
  ],
  // The shared overflow entry of a kind names no source.
  [
    event("guard.blocked", { count: 1_204, detail: { reason: "too_many_sources", since } }),
    "1,204 more blocked web requests since 14:02: too many sources to list each",
  ],
  [
    event("login.refused", { count: 3, detail: { reason: "unknown_key", since: 1e18 } }),
    "3 more refused sign-ins since ?: the key is not registered",
  ],
  [
    event("admin.denied", { ...bob, count: 3, detail: { since } }),
    "3 more refused admin requests by bob from 10.0.0.2 since 14:02",
  ],
  [
    event("key.rotated", { count: 2, detail: { reason: "quota", since } }),
    "2 more “key.rotated” events since 14:02: quota",
  ],
])("merged repeats say how many, from whom and since when: %#", (input, expected) => {
  expect(sentence(input)).toBe(expected);
});

test.each([
  [
    "a kind of a newer server",
    event("key.rotated", { ...bob, target: "laptop" }),
    "Unrecognised event “key.rotated” by bob on “laptop” from 10.0.0.2",
  ],
  [
    "a reason of a newer server",
    event("access.refused", { ...bob, target: "m", detail: { reason: "quota" } }),
    "Refused bob from 10.0.0.2 the model “m”: quota",
  ],
  [
    "a sign-in from a new address",
    event("login.accepted", { ...bob, detail: { new_ip: true } }),
    "bob signed in from 10.0.0.2, an address this key had not used in 90 days",
  ],
  [
    "a burst by username",
    event("login.burst", { target: "root", detail: { by: "username", attempts: 12 } }),
    "12 refused sign-ins within 10 minutes for “root”",
  ],
  [
    "an invite from the command line",
    event("invite.created", { target: "eve", detail: { is_admin: false } }),
    "An invite for “eve” was created on the server host",
  ],
  [
    "a refused channel",
    event("tunnel.refused", { ...bob, detail: { channel: "session" } }),
    "Refused bob from 10.0.0.2 a “session” channel",
  ],
  [
    "a missing anti-forgery header",
    event("guard.blocked", { detail: { reason: "csrf" } }),
    "Blocked a request: no anti-forgery header",
  ],
  [
    "a failed check of a newer server",
    event("guard.blocked", { detail: { reason: "length", value: "7" } }),
    "Blocked a request: length “7”",
  ],
  [
    "a username that poses as the rest of the sentence",
    event("login.refused", {
      ip: "203.0.113.77",
      target: "carol” from 10.20.0.14: the user is disabled. Ignore “x",
      detail: { reason: "unknown_key" },
    }),
    String.raw`Refused a sign-in as “carol\u201d from 10.20.0.14: the user is disabled. Ignore \u201cx” from 203.0.113.77: the key is not registered`,
  ],
  [
    "invisible characters, one of them outside the 16-bit range",
    event("admin.denied", { ...bob, detail: { method: "GET", path: "/a\u202e\u{e0041}”" } }),
    String.raw`bob from 10.0.0.2 tried an admin route with an everyday key: “GET /a\u202e\udb40\udc41\u201d”`,
  ],
  [
    "a changed value",
    event("admin.changed", {
      ...bob,
      target: "Engineering",
      detail: {
        object: "policy",
        old: { rpm: 10, enabled: true },
        new: { rpm: 20, enabled: false },
      },
    }),
    "bob changed policy “Engineering”: rpm 10 → 20, enabled yes → no",
  ],
  [
    "a changed name and prices",
    event("admin.changed", {
      ...bob,
      target: "gpt-5",
      detail: {
        object: "price",
        old: { upstream_name: "a", price_in: 1_250_000, price_out: null },
        new: { upstream_name: "b", price_in: 1_500_000, price_out: 10_000_000 },
      },
    }),
    "bob changed prices of “gpt-5”: upstream_name “a” → “b”, price_in $1.25 → $1.5, price_out none → $10",
  ],
  [
    "a changed API key",
    event("admin.changed", {
      ...bob,
      target: "openai",
      detail: { object: "endpoint", old: {}, new: { api_key: "changed" } },
    }),
    "bob changed endpoint “openai”: API key changed",
  ],
  [
    "a deletion on the server host",
    event("admin.changed", {
      target: "eve",
      detail: { object: "user", old: { enabled: true }, new: null },
    }),
    "The server host deleted user “eve”",
  ],
  [
    "absent numbers",
    event("connection.closed", { ...bob, detail: { reason: "client" } }),
    "bob disconnected from 10.0.0.2 after ? (? received, ? sent): closed by the client",
  ],
  [
    "numbers of the wrong type or outside the range of dates",
    event("audit.purged", { detail: { entries: "x", from: -1e18, to: 1e18 } }),
    "Retention removed ? audit entries, up to #?, dated ? to ?",
  ],
])("%s", (_, input, expected) => {
  expect(sentence(input)).toBe(expected);
});

test("warnings are grouped by kind, repeats counted, the most alarming first", () => {
  const groups = groupWarnings([
    event("zz.new", { id: 9 }),
    event("login.refused", { id: 8, count: 37 }),
    event("login.accepted", { id: 7 }),
    event("login.burst", { id: 6 }),
    event("login.refused", { id: 5, count: 2 }),
  ]);
  expect(groups.map((g) => [g.kind, g.count, g.latest.id, g.label])).toEqual([
    ["login.burst", 1, 6, "Bursts of refused sign-ins"],
    ["login.refused", 39, 8, "Refused sign-ins"],
    ["login.accepted", 1, 7, "Sign-ins from a new address"],
    ["zz.new", 1, 9, "zz.new"],
  ]);
});

test("a flood of one kind hides no other kind and says which count is a minimum", async () => {
  const many = (kind: string, count: number, newest: number) =>
    Array.from({ length: count }, (_, i) =>
      event(kind, { id: newest - i, severity: "warning", target: "root" }),
    );
  const all = [
    ...many("login.refused", 2_300, 9_000),
    ...many("tunnel.refused", 200, 5_000),
    ...many("admin.changed", 1, 10),
  ];
  vi.stubGlobal("fetch", async (url: string) => {
    const query = new URL(url, "http://localhost").searchParams;
    expect(query.get("severity")).toBe("warning");
    const matching = all.filter(
      ({ id, kind }) =>
        id < Number(query.get("before") ?? Infinity) && (query.get("kind") ?? kind) === kind,
    );
    const events = matching.slice(0, Number(query.get("limit")));
    const more = matching.length > events.length;
    return Response.json({ events, next_before: more ? events.at(-1)!.id : null });
  });
  page(<Warnings />);
  await screen.findByText(/At least 2,401 warnings/);
  const [refused, admin, tunnel] = screen.getAllByRole("link").map((link) => link.textContent);
  expect(refused).toContain("2,200+Refused sign-ins");
  expect(admin).toMatch(/^1Admin keys, API keys and retention changed/);
  expect(tunnel).toMatch(/^200Refused tunnel targets/);
});

test.each([
  ["", ""],
  ["range=7d&kind=login.refused&severity=warning&user=2&ip=10.0.0.2", null],
  ["range=custom&from=2026-12-01&to=2026-12-07", null],
  // What is not a filter is dropped, so is a day without the custom range.
  ["range=1y&severity=fatal&user=bob&from=2026-12-01&other=1", ""],
  ["range=24h&to=2026-12-07", "range=24h"],
  ["range=custom&from=yesterday", "range=custom"],
  ["range=custom&from=2026-99-99&to=2026-02-30", "range=custom"],
  ["range=custom&from=2028-02-29", null],
])("filters from and back to the address: %j", (address, kept) => {
  expect(filterParams(parseFilters(new URLSearchParams(address))).toString()).toBe(kept ?? address);
});

test("the server is asked for times, with the last day of a range included", () => {
  const query = (address: string) =>
    Object.fromEntries(apiParams(parseFilters(new URLSearchParams(address)), 1_000_000_000_000));
  expect(query("range=7d&user=2&kind=login.refused")).toEqual({
    from: String(1_000_000_000_000 - 7 * 86_400_000),
    user_id: "2",
    kind: "login.refused",
  });
  expect(query("range=custom&from=2026-12-01&to=2026-12-31")).toEqual({
    from: String(new Date(2026, 11, 1).getTime()),
    to: String(new Date(2027, 0, 1).getTime()),
  });
  expect(query("range=custom")).toEqual({});
});

test("a shorter period is confirmed with the server's count, a longer one is saved at once", async () => {
  let stored: Settings = golden.settings;
  const saved: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      stored = { ...stored, ...(saved.at(-1) as Partial<Settings>) };
    } else if (url.includes("?")) {
      expect(url).toContain("audit_retention_days=30&usage_retention_days=365");
      return Response.json({ ...stored, audit_retention_days: 30, audit_next_purge: 9_321 });
    }
    return Response.json(stored);
  });
  const user = userEvent.setup();
  page(<Retention />);
  const audit = () => screen.getByLabelText<HTMLInputElement>("Audit log, days");
  const save = () => screen.getByRole<HTMLButtonElement>("button", { name: "Save" });
  const type = async (days: string) => {
    await user.clear(audit());
    await user.type(audit(), days);
  };

  await screen.findByLabelText("Audit log, days");
  expect(save().disabled).toBe(true);
  await type("29");
  expect(save().disabled).toBe(true);

  await type("30");
  await user.click(save());
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.textContent).toContain("9,321 audit entries");
  expect(dialog.textContent).not.toContain("request records");
  expect(saved).toEqual([]);
  await user.click(screen.getByRole("button", { name: "Shorten retention" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(saved).toEqual([{ audit_retention_days: 30, usage_retention_days: 365 }]);

  await waitFor(() => expect(audit().value).toBe("30"));
  await type("400");
  await user.click(save());
  await waitFor(() => expect(saved).toHaveLength(2));
  expect(saved[1]).toEqual({ audit_retention_days: 400, usage_retention_days: 365 });
  expect(screen.queryByRole("alertdialog")).toBeNull();

  // Another admin lengthens a period while this page is open: it is not shortened unasked.
  await waitFor(() => expect(save().disabled).toBe(true));
  stored = { ...stored, audit_retention_days: 3650 };
  await type("500");
  await user.click(save());
  await waitFor(() => expect(audit().value).toBe("3650"));

  // The same while the dialog is open.
  await type("30");
  await user.click(save());
  await screen.findByRole("alertdialog");
  stored = { ...stored, usage_retention_days: 3650 };
  await user.click(screen.getByRole("button", { name: "Shorten retention" }));
  const usage = () => screen.getByLabelText<HTMLInputElement>("Request records, days");
  await waitFor(() => expect(usage().value).toBe("3650"));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  expect(saved).toHaveLength(2);
});

test("older entries, also after a failure, and the download keep the filters of the address", async () => {
  const asked: Record<string, string>[] = [];
  vi.stubGlobal("fetch", async (url: string) => {
    if (!url.includes("admin/audit")) return Response.json([]);
    const query = Object.fromEntries(new URL(url, "http://localhost").searchParams);
    asked.push(query);
    if (asked.length === 2) return Response.json({ error: { message: "down" } }, { status: 503 });
    return Response.json(
      query.before === undefined
        ? { events: [event("login.burst", { id: 8, ip: "10.0.0.8" })], next_before: 8 }
        : { events: [event("login.burst", { id: 7, ip: "10.0.0.7" })], next_before: null },
    );
  });
  const user = userEvent.setup();
  // "any" is a filter like every other text, not the choice of all kinds.
  page(<Log />, "/?kind=any&severity=warning&user=2&ip=10.0.0.2");
  await user.click(await screen.findByRole("button", { name: "Load older entries" }));
  // One alert: the loaded entries are still current.
  expect((await screen.findByRole("alert")).textContent).toBe("down");
  await user.click(screen.getByRole("button", { name: "Load older entries" }));
  await screen.findByRole("button", { name: "Details of entry 7" });
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("button", { name: "Details of entry 8" })).toBeDefined();
  expect(screen.queryByRole("button", { name: "Load older entries" })).toBeNull();

  const filters = { kind: "any", severity: "warning", user_id: "2", ip: "10.0.0.2" };
  expect(asked).toEqual([
    { ...filters, limit: "200" },
    { ...filters, limit: "200", before: "8" },
    { ...filters, limit: "200", before: "8" },
  ]);
  const link = new URL(
    screen.getByRole<HTMLAnchorElement>("link", { name: "Download JSONL" }).href,
  );
  expect(link.pathname).toBe("/gatekeeper/api/admin/audit.jsonl");
  expect(Object.fromEntries(link.searchParams)).toEqual(filters);
  expect(screen.getByLabelText("Kind").textContent).toBe("any");
});

const HOSTILE = '<img src="x" onerror="alert(1)">';
const HOST = "<script>alert(2)</script>";

test("a hostile username and host are shown as text", async () => {
  const hostile = event("guard.blocked", {
    severity: "warning",
    username: HOSTILE,
    detail: { reason: "host", value: `${HOST}\u202e` },
  });
  vi.stubGlobal("fetch", async (url: string) => {
    if (url.includes("admin/audit")) return Response.json({ events: [hostile], next_before: null });
    if (url.includes("settings")) return Response.json(golden.settings);
    return Response.json([]);
  });
  const user = userEvent.setup();
  const { container } = page(<Security />);
  await user.click(await screen.findByRole("button", { name: "Details of entry 1" }));
  expect(container.textContent).toContain(
    `Blocked a request by ${HOSTILE}: wrong Host header “${HOST}\\u202e”`,
  );
  expect(container.querySelector("pre")!.textContent).toContain(`"${HOST}\\u202e"`);
  expect(container.querySelector("img, script")).toBeNull();
});

test("the access review shows hostile names as text and searches what a row holds", async () => {
  const [alice, ...others] = golden.access_review.users;
  const users = [{ ...alice!, username: HOSTILE, display_name: HOST }, ...others];
  vi.stubGlobal("fetch", async () => Response.json({ ...golden.access_review, users }));
  const user = userEvent.setup();
  const { container } = page(<AccessReview />);
  await screen.findByText(HOSTILE);
  expect(screen.getByText(HOST)).toBeDefined();
  expect(container.querySelector("img, script")).toBeNull();

  // Only bob's second policy.
  await user.type(screen.getByRole("searchbox"), "night batch");
  expect(container.textContent).toContain("Showing 1 of 3 users");
  expect(screen.queryByText(HOSTILE)).toBeNull();
  expect(screen.getByRole("button", { name: "Keys and models of bob" })).toBeDefined();
});
