// @vitest-environment jsdom
import type { AuditEvent, AuditKind } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router";
import { expect, test, vi } from "vitest";

import { INHERIT_ALL } from "../../../policy/describe";
import { inScope } from "../../../test-queries";
import { AccessReview } from "../AccessReview";
import { Security } from "../Security";
import { groupWarnings, KINDS, sentence } from "./events";
import { apiParams, filterParams, parseFilters } from "./filters";
import { Log } from "./Log";
import { Warnings } from "./Warnings";

const page = (children: ReactNode, address = "/") =>
  render(<MemoryRouter initialEntries={[address]}>{children}</MemoryRouter>, { wrapper: inScope() });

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

/** More than an unchanged value shows. */
const LONG = "Platform engineering and site reliability, office in Berlin";
const MORNING = { days: ["mon", "tue", "wed", "thu", "fri"], from: "07:00", to: "12:00" };
const SUPPORT = { ...INHERIT_ALL, kind: "group", name: "Support" };

const bob = { username: "bob", ip: "10.0.0.2" };
const alice = { username: "alice" };

/** One event of each kind that the audit fixtures do not have. */
const NOT_IN_FIXTURES = [
  event("admin.opened", { username: "service/ann", ip: "10.0.0.9" }),
  event("limit.warning", {
    username: "bob",
    target: "Engineering",
    detail: {
      limit: "tokens_in",
      source: "policy",
      shared: true,
      amount: 2_000_000,
      used: 1_600_000,
      month: "2026-12",
    },
  }),
  event("limit.used_up", {
    target: "openai",
    detail: {
      limit: "budget",
      source: "assignment",
      shared: true,
      amount: 2_000_000_000,
      used: 2_000_412_500,
      month: "2026-12",
    },
  }),
];

test("every kind reads as a sentence", () => {
  const expected: Record<AuditKind, string> = {
    "login.accepted": "alice signed in with an admin key from 10.20.0.14",
    "connection.closed":
      "bob disconnected from 10.20.0.31 after 2 h 5 min (14.3 MB received, 2.1 MB sent): the client stopped answering",
    "admin.changed": "alice created admin key “bob/bob-admin”",
    "token.changed": "alice created token “bob/openai”",
    "access.refused": "Refused bob from 10.20.0.31 the model “gpt-5”: not allowed for this user",
    "login.burst": "10 refused sign-ins within 10 minutes from 203.0.113.77",
    "login.refused": "Refused a sign-in as “root” from 203.0.113.77: the key is not registered",
    "login.preauth_dropped":
      "Dropped a connection from 203.0.113.77 before sign-in: too many pending connections from this address",
    "guard.blocked": "Blocked a request by bob from 10.20.0.31: wrong Host header “evil.example”",
    "tunnel.refused": "Refused bob from 10.20.0.31 a tunnel to “10.0.0.11:22”",
    "admin.denied":
      "bob from 10.20.0.31 tried an admin route without an admin key: “GET /gatekeeper/api/admin/users”",
    "invite.used": "An invite for “bob” was used from 10.20.0.31",
    "invite.created": "alice created an admin invite for “bob”",
    "invite.refused": "Refused the invite for “bob” from 192.0.2.8: already used",
    "audit.purged":
      "Retention removed 412 audit entries, up to #618, dated Dec 28, 2025 to Dec 29, 2025",
    "admin.opened": "service/ann opened the admin pages from 10.0.0.9",
    "limit.warning":
      "The group's monthly input token limit of the policy block “Engineering” has reached its warning level after a request by bob: 1,600,000 of 2,000,000 tokens used in 2026-12",
    "limit.used_up":
      "The organization's monthly budget of the provider “openai” is used up: $2000.41 of $2000 used in 2026-12",
  };
  const events = [...golden.audit_page.events, ...NOT_IN_FIXTURES];
  for (const kind of Object.keys(KINDS)) {
    const single = events.find((e) => e.kind === kind && e.count === 1);
    expect(single && sentence(single), kind).toBe(expected[kind as AuditKind]);
  }
});

/** The sentence up to the reason, for the kinds that have reasons of tenants. */
const BEFORE_REASON = {
  "login.refused": "Refused a sign-in as “x” from 10.0.0.2",
  "connection.closed": "bob disconnected from 10.0.0.2 after ? (? received, ? sent)",
  "invite.refused": "Refused the invite for “x” from 10.0.0.2",
  "access.refused": "Refused bob from 10.0.0.2 the model “x”",
};

test.each<[keyof typeof BEFORE_REASON, string, string]>([
  ["login.refused", "unknown_tenant", "the organization does not exist"],
  ["login.refused", "tenant_suspended", "the organization is suspended"],
  ["login.refused", "tenant_ended", "the organization's end date has passed"],
  ["login.refused", "access_ended", "the user's access has ended"],
  ["login.refused", "tenant_connections", "the organization has too many open connections"],
  ["login.refused", "not_an_admin_key", "a service admin needs an admin key"],
  ["connection.closed", "tenant_suspended", "the organization was suspended"],
  ["connection.closed", "tenant_ended", "the organization's end date passed"],
  ["connection.closed", "access_ended", "the user's access ended"],
  ["invite.refused", "unknown_tenant", "the organization does not exist"],
  ["invite.refused", "tenant_suspended", "the organization is suspended"],
  ["invite.refused", "tenant_ended", "the organization's end date has passed"],
  ["invite.refused", "full", "all seats are used"],
  ["invite.refused", "closed", "the code was closed"],
  ["invite.refused", "name_taken", "the username is taken"],
  ["invite.refused", "quota", "the organization has as many users as it may have"],
  ["access.refused", "monthly_limit", "a monthly limit is used up"],
])("%s for the reason %s", (kind, reason, words) => {
  const input = event(kind, { ...bob, target: "x", detail: { reason } });
  expect(sentence(input)).toBe(`${BEFORE_REASON[kind]}: ${words}`);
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
    "bob signed in from 10.0.0.2, an address that the audit log did not have for this key (last 90 days, or less if it is kept for less)",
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
    "a new seat code",
    event("invite.created", { ...alice, detail: { is_admin: false, seat_invite: 3, seats: 20 } }),
    "alice created seat code “3” with 20 seats",
  ],
  [
    "a join with a seat code",
    event("invite.used", {
      ip: "10.0.0.2",
      target: "eve",
      detail: { is_admin: false, seat_invite: 3, created_by: "alice" },
    }),
    "“eve” joined with seat code “3” of alice from 10.0.0.2",
  ],
  [
    "a seat code without a free seat",
    event("invite.refused", { detail: { reason: "full", seat_invite: 3, created_by: "alice" } }),
    "Refused seat code “3”: all seats are used",
  ],
  [
    "a username that is taken",
    event("invite.refused", { target: "eve", detail: { reason: "name_taken", seat_invite: 3 } }),
    "Refused seat code “3” for “eve”: the username is taken",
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
  ...["/gatekeeper/api/service/users", "/gatekeeper/service"].map((path): [string, AuditEvent, string] => [
    `a key of an organization on ${path}`,
    event("admin.denied", { ...bob, detail: { method: "GET", path } }),
    `bob from 10.0.0.2 tried a route of service admins without being one: “GET ${path}”`,
  ]),
  [
    "invisible characters, one of them outside the 16-bit range",
    event("admin.denied", { ...bob, detail: { method: "GET", path: "/a\u202e\u{e0041}”" } }),
    String.raw`bob from 10.0.0.2 tried an admin route without an admin key: “GET /a\u202e\udb40\udc41\u201d”`,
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
    "changed, new and removed blocks and links of a policy",
    event("admin.changed", {
      ...bob,
      target: "Engineering",
      detail: {
        object: "policy",
        old: {
          "block 1": { ...INHERIT_ALL, kind: "group", name: LONG, rpm: 10, windows: [MORNING] },
          "block 2": { ...INHERIT_ALL, kind: "user", name: "eve", rpm: 5 },
          "link 2 3": `${LONG} -> openai`,
        },
        new: {
          "block 1": {
            ...{ ...INHERIT_ALL, kind: "group", name: LONG, rpm: 20, windows: "any" },
            ...{ concurrency: "unlimited", counting: "shared" },
          },
          "block 4": { ...INHERIT_ALL, kind: "model", name: "gpt-5", rpm: 3, qos: "high" },
          "block 5": { ...INHERIT_ALL, kind: "provider", name: "openai", all_models: true },
          "block 6": { ...INHERIT_ALL, kind: "user", name: "frank" },
          "link 3 4": "openai -> gpt-5",
        },
      },
    }),
    `bob changed policy “Engineering”: group “${LONG}” (Requests/min 10 → 20, Running at once inherits → unlimited, Time Mon–Fri 07:00–12:00 → any time, Count limits per member → shared), removed user “eve”, removed link “${LONG} -> openai”, added model “gpt-5” (Requests/min 3, Priority class High), added provider “openai” (All models yes), added user “frank”, added link “openai -> gpt-5”`,
  ],
  [
    "a block pointed at another group, and one at another model",
    event("admin.changed", {
      ...bob,
      target: "Office",
      detail: {
        object: "policy",
        old: {
          "block 1": { ...SUPPORT, rpm: 10 },
          "block 3": { ...INHERIT_ALL, kind: "model", name: "gpt-5-mini" },
          "link 1 2": "Support -> openai",
          "link 2 3": "openai -> gpt-5-mini",
        },
        new: {
          "block 1": { ...SUPPORT, name: "Research", rpm: 20 },
          "block 3": { ...INHERIT_ALL, kind: "model", name: "gpt-5" },
          "link 1 2": "Research -> openai",
          "link 2 3": "openai -> gpt-5",
        },
      },
    }),
    "bob changed policy “Office”: group “Support” → group “Research” (Requests/min 10 → 20), model “gpt-5-mini” → model “gpt-5”, link “Support -> openai” → “Research -> openai”, link “openai -> gpt-5-mini” → “openai -> gpt-5”",
  ],
  [
    "a new policy",
    event("admin.changed", {
      ...bob,
      target: "Office",
      detail: {
        object: "policy",
        old: null,
        new: {
          "block 1": SUPPORT,
          "block 2": { ...INHERIT_ALL, kind: "user", name: "eve" },
          "block 3": { ...INHERIT_ALL, kind: "provider", name: "openai" },
          "block 4": { ...INHERIT_ALL, kind: "model", name: "gpt-5" },
          "block 5": { ...INHERIT_ALL, kind: "model", name: "gpt-5-mini" },
          "block 6": { ...INHERIT_ALL, kind: "provider", name: "local", all_models: true },
          "block 7": { ...INHERIT_ALL, kind: "provider", name: "anthropic" },
          "block 8": { ...INHERIT_ALL, kind: "user", name: "not linked" },
          enabled: true,
          "link 1 3": "Support -> openai",
          "link 1 7": "Support -> anthropic",
          "link 2 3": "eve -> openai",
          "link 2 6": "eve -> local",
          "link 3 4": "openai -> gpt-5",
          "link 3 5": "openai -> gpt-5-mini",
          name: "Office",
        },
      },
    }),
    "bob created policy “Office”: group “Support”, user “eve” may use “gpt-5”, “gpt-5-mini” of “openai”; user “eve” may use every model of “local”",
  ],
  [
    "a new policy that is off and empty",
    event("admin.changed", {
      ...bob,
      target: "Office",
      detail: { object: "policy", old: null, new: { enabled: false, name: "Office" } },
    }),
    "bob created policy “Office” (not enabled): it lets nobody in",
  ],
  [
    "a new model that is published at once",
    event("admin.changed", {
      ...bob,
      target: "gpt-5",
      detail: { object: "model", old: null, new: { published: true } },
    }),
    "bob created model “gpt-5”, published",
  ],
  [
    "the end of the second of two time windows",
    event("admin.changed", {
      ...bob,
      target: "Office",
      detail: {
        object: "policy",
        old: { "block 1": { ...SUPPORT, windows: [MORNING, { ...MORNING, from: "13:00", to: "20:00" }] } },
        new: { "block 1": { ...SUPPORT, windows: [MORNING, { ...MORNING, from: "13:00", to: "23:00" }] } },
      },
    }),
    "bob changed policy “Office”: group “Support” (Time Mon–Fri 07:00–12:00 and Mon–Fri 13:00–20:00 → Mon–Fri 07:00–12:00 and Mon–Fri 13:00–23:00)",
  ],
  [
    "long names that differ at the end",
    event("admin.changed", {
      ...bob,
      target: "qwen3-coder",
      detail: {
        object: "model",
        old: {
          description: "a",
          endpoints: [{ endpoint: "gpu-01", upstream_name: `Qwen/${LONG}` }],
          public_name: LONG,
        },
        new: {
          description: "b",
          endpoints: [{ endpoint: "gpu-01", upstream_name: `Qwen/${LONG}-FP8` }],
          public_name: `${LONG}-fp8`,
        },
      },
    }),
    `bob changed model “qwen3-coder”: description changed, endpoints added “gpu-01” as “Qwen/${LONG}-FP8”, removed “gpu-01” as “Qwen/${LONG}”, public_name “${LONG}” → “${LONG}-fp8”`,
  ],
  [
    "a long list with one item more and one less",
    event("admin.changed", {
      ...bob,
      target: "Support",
      detail: {
        object: "group",
        old: { members: ["alexandra", "bernadette", "christopher", "dominique", "eve"] },
        new: { members: ["alexandra", "bernadette", "christopher", "dominique", "frank"] },
      },
    }),
    "bob changed group “Support”: members added “frank”, removed “eve”",
  ],
  [
    "group members added and removed",
    event("admin.changed", {
      ...bob,
      target: "Support",
      detail: {
        object: "group",
        old: {},
        new: { members_added: ["frank"], members_removed: ["eve"] },
      },
    }),
    "bob changed group “Support”: added “frank”, removed “eve”",
  ],
  [
    "a renamed group with a removed member",
    event("admin.changed", {
      ...bob,
      target: "Support",
      detail: {
        object: "group",
        old: { name: "Support" },
        new: { members_removed: ["eve"], name: "Desk" },
      },
    }),
    "bob changed group “Support”: name “Support” → “Desk”, removed “eve”",
  ],
  [
    "a user joining a group by seat code",
    event("admin.changed", {
      key_fingerprint: "SHA512:k",
      target: "Support",
      detail: {
        object: "group",
        old: {},
        new: { members_added: ["carol"] },
      },
    }),
    "A seat code changed group “Support”: added “carol”",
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
    "changed terms of an assignment",
    event("admin.changed", {
      ...bob,
      target: "acme/openai",
      detail: {
        object: "assignment",
        old: { budget: 2_000_000_000, tokens_in: 1_000 },
        new: { budget: 2_500_000, tokens_in: 2_000 },
      },
    }),
    "bob changed assignment “acme/openai”: budget $2000 → $2.5, tokens_in 1000 → 2000",
  ],
  [
    "an invite of a disabled user",
    event("invite.refused", { target: "carol", detail: { reason: "user_disabled" } }),
    "Refused the invite for “carol”: the user is disabled",
  ],
  [
    "a public address given back to the config file",
    event("admin.changed", {
      ...bob,
      detail: {
        object: "setting",
        old: { public_address: "gate.example.com:2222" },
        new: { public_address: null },
      },
    }),
    "bob changed settings: public_address “gate.example.com:2222” → the config file's value",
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
    "changed terms of an organization, whose contact data is not in the log",
    event("admin.changed", {
      ...bob,
      target: "globex",
      detail: {
        object: "tenant",
        old: { ends_at: null },
        new: {
          ends_at: Date.UTC(2026, 11, 1, 12),
          company: "changed",
          contact: "changed",
          email: "changed",
          note: "changed",
        },
      },
    }),
    "bob changed organization “globex”: ends_at none → Dec 1, 2026, company changed, contact changed, email changed, note changed",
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
    "a user whom a seat code created",
    event("admin.changed", {
      key_fingerprint: "SHA512:x",
      target: "eve",
      detail: { object: "user", old: null, new: { enabled: true } },
    }),
    "A seat code created user “eve”",
  ],
  [
    "a closed seat code",
    event("admin.changed", {
      ...alice,
      target: "3",
      detail: { object: "seat_invite", old: { closed: false }, new: { closed: true } },
    }),
    "alice changed seat code “3”: closed no → yes",
  ],
  [
    "an endpoint created on a new host",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: null, new: { api_key: "changed", user_tokens: "deleted" } },
    }),
    "alice created endpoint “openai/b” with an API key, user tokens of the provider deleted, because the host is new",
  ],
  [
    "an endpoint created on a new host that keeps the tokens",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: null, new: { user_tokens: "sent to a new host" } },
    }),
    "alice created endpoint “openai/b”, user tokens of the provider sent to the new host",
  ],
  [
    "an endpoint created with tokens a newer server treats otherwise",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: null, new: { user_tokens: "shredded" } },
    }),
    "alice created endpoint “openai/b”, user tokens of the provider shredded",
  ],
  [
    "an endpoint moved to a new host",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: { weight: 1 }, new: { weight: 2, user_tokens: "deleted" } },
    }),
    "alice changed endpoint “openai/b”: weight 1 → 2, user tokens of the provider deleted, because the host is new",
  ],
  [
    "an endpoint moved to a new host with the tokens",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: {}, new: { user_tokens: "sent to a new host" } },
    }),
    "alice changed endpoint “openai/b”: user tokens of the provider sent to the new host",
  ],
  [
    "a move with tokens a newer server treats otherwise",
    event("admin.changed", {
      ...alice,
      target: "openai/b",
      detail: { object: "endpoint", old: {}, new: { user_tokens: "toString" } },
    }),
    "alice changed endpoint “openai/b”: user tokens of the provider toString",
  ],
  [
    "a replaced token",
    event("token.changed", {
      ...bob,
      target: "bob/openai",
      detail: { object: "token", old: {}, new: { token: "changed" } },
    }),
    "bob changed token “bob/openai”: token replaced",
  ],
  [
    "a removed token",
    event("token.changed", {
      ...bob,
      target: "bob/openai",
      detail: { object: "token", old: { token: "set" }, new: null },
    }),
    "bob deleted token “bob/openai”",
  ],
  [
    "a provider name that poses as the rest of a token sentence",
    event("token.changed", {
      ...bob,
      target: "bob/openai”: token replaced",
      detail: { object: "token", old: null, new: { token: "set" } },
    }),
    String.raw`bob created token “bob/openai\u201d: token replaced”`,
  ],
  [
    "a request without the user's token",
    event("access.refused", { ...bob, target: "m", detail: { reason: "no_token" } }),
    "Refused bob from 10.0.0.2 the model “m”: the user's own token is missing",
  ],
  [
    "a limit that only the actor has used up",
    event("limit.used_up", {
      ...bob,
      target: "engineering",
      detail: {
        limit: "budget",
        source: "policy",
        shared: false,
        amount: 50_000_000,
        used: 50_000_000,
        month: "2026-12",
      },
    }),
    "bob's monthly budget of the policy block “engineering” is used up: $50 of $50 used in 2026-12",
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
  expect(admin).toMatch(/^1Admin keys, API keys and settings changed/);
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

test.each([
  [
    "shows the current periods",
    async () =>
      Response.json({
        ...golden.settings,
        audit_retention_days: 3650,
        usage_retention_days: 30,
      }),
    "Kept for: audit log 3,650 days, request records 30 days.",
  ],
  [
    "says that they are being read",
    () => new Promise<Response>(() => {}),
    "Reading the retention periods…",
  ],
  [
    "says why they could not be read",
    async () => Response.json({ error: { message: "restarting" } }, { status: 503 }),
    "The retention periods could not be read: restarting",
  ],
])("the page %s, with a link to change them", async (_, answer, text) => {
  vi.stubGlobal("fetch", async (url: string) => {
    if (url.includes("settings")) return answer();
    if (url.includes("admin/audit")) return Response.json({ events: [], next_before: null });
    return Response.json([]);
  });
  page(<Security />);
  const link = screen.getByRole("link", { name: "Change in Settings" });
  expect(link.getAttribute("href")).toBe("/admin/settings");
  await waitFor(() => expect(link.parentElement!.textContent).toContain(text));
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

test("the access review marks a model without a token and filters for such users", async () => {
  const [alice, bobRow, ...others] = golden.access_review.users;
  const [first, ...rest] = bobRow!.models;
  const missing = { ...bobRow!, models: [{ ...first!, token_missing: true }, ...rest] };
  const users = [alice!, missing, ...others];
  vi.stubGlobal("fetch", async () => Response.json({ ...golden.access_review, users }));
  const user = userEvent.setup();
  const { container } = page(<AccessReview />);

  expect(await screen.findAllByText("token missing")).toHaveLength(1);
  await user.click(screen.getByRole("combobox", { name: "Show" }));
  await user.click(screen.getByRole("option", { name: "With a missing token" }));
  expect(container.textContent).toContain("Showing 1 of 3 users");
  screen.getByRole("button", { name: `Keys and models of ${missing.username}` });
  expect(screen.getAllByText("token missing")).toHaveLength(1);
});

test("the access review names the monthly limits of a path", async () => {
  const [alice, ...others] = golden.access_review.users;
  const [first, ...rest] = alice!.models;
  const limited = { ...first!, budget: 12_500_000, tokens_out: 2000 };
  const users = [{ ...alice!, models: [limited, ...rest] }, ...others];
  vi.stubGlobal("fetch", async () => Response.json({ ...golden.access_review, users }));
  const user = userEvent.setup();
  page(<AccessReview />);

  const open = { name: `Keys and models of ${alice!.username}` };
  await user.click(await screen.findByRole("button", open));
  screen.getByText("$12.5");
  screen.getByText("2,000 tokens out");
  expect(screen.queryByText(/tokens in$/)).toBeNull();
});
