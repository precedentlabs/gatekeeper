/** Audit events in words. Every value of an event is data from outside: it stays plain text. */
import type {
  AuditDetails,
  AuditEvent,
  AuditKind,
  BlockSettings,
} from "@gatekeeper/shared/api";
import { formatCount, formatDate } from "@gatekeeper/shared/format";
import { formatUsd } from "@gatekeeper/shared/money";

import { MONTHLY_KINDS, monthlyAmounts, STATES } from "../../../limits/view";
import { describeChanges } from "../../../policy/describe";

/**
 * Listed in this order, the most alarming first. `warning` names the warning entries of a kind
 * whose other entries are routine.
 */
export const KINDS: Record<AuditKind, { label: string; warning?: string }> = {
  "login.burst": { label: "Bursts of refused sign-ins" },
  "login.refused": { label: "Refused sign-ins" },
  "admin.denied": { label: "Admin routes tried without the rights" },
  "admin.changed": {
    label: "Admin changes",
    warning: "Admin keys, API keys and settings changed",
  },
  "token.changed": { label: "User tokens changed", warning: "Tokens of other users changed" },
  "admin.opened": { label: "Admin pages opened by service admins" },
  "invite.refused": { label: "Refused invites" },
  "invite.used": { label: "Invites used", warning: "Admin invites used" },
  "invite.created": { label: "Invites created", warning: "Admin invites created" },
  "login.accepted": { label: "Sign-ins", warning: "Sign-ins from a new address" },
  "tunnel.refused": { label: "Refused tunnel targets" },
  "guard.blocked": { label: "Blocked web requests" },
  "access.refused": { label: "Refused model requests" },
  "limit.used_up": { label: "Monthly limits used up" },
  "limit.warning": { label: "Monthly limits at their warning level" },
  "login.preauth_dropped": { label: "Dropped before sign-in" },
  "connection.closed": { label: "Closed connections" },
  "audit.purged": { label: "Audit log purges" },
};

const ORDER = Object.keys(KINDS);

const isKnown = (kind: string): kind is AuditKind => Object.hasOwn(KINDS, kind);

export type WarningGroup = { kind: string; label: string; count: number; latest: AuditEvent };

/** `events` are warnings, newest first. `count` includes the repeats an entry stands for. */
export function groupWarnings(events: AuditEvent[]): WarningGroup[] {
  const groups = new Map<string, WarningGroup>();
  for (const event of events) {
    const group = groups.get(event.kind);
    if (group) group.count += event.count;
    else {
      const names = isKnown(event.kind) ? KINDS[event.kind] : { label: event.kind };
      groups.set(event.kind, {
        kind: event.kind,
        label: names.warning ?? names.label,
        count: event.count,
        latest: event,
      });
    }
  }
  const rank = ({ kind }: WarningGroup) => (isKnown(kind) ? ORDER.indexOf(kind) : ORDER.length);
  return [...groups.values()].sort((a, b) => rank(a) - rank(b));
}

type Words<K extends AuditKind, Key extends keyof AuditDetails[K]> = Record<
  Exclude<AuditDetails[K][Key] & string, "too_many_sources">,
  string
>;

const REFUSED: Words<"login.refused", "reason"> = {
  unknown_key: "the key is not registered",
  wrong_user: "the key belongs to another user",
  user_disabled: "the user is disabled",
  too_many_connections: "the key has too many open connections",
  unknown_tenant: "the organization does not exist",
  tenant_suspended: "the organization is suspended",
  tenant_ended: "the organization's end date has passed",
  access_ended: "the user's access has ended",
  tenant_connections: "the organization has too many open connections",
  not_an_admin_key: "a service admin needs an admin key",
};

const DROPPED: Words<"login.preauth_dropped", "reason"> = {
  timeout: "it did not sign in in time",
  ip_limit: "too many pending connections from this address",
  total_limit: "too many pending connections",
};

const CLOSED: Words<"connection.closed", "reason"> = {
  client: "closed by the client",
  keepalive: "the client stopped answering",
  disabled: "the user was disabled",
  key_removed: "the key was removed or changed",
  shutdown: "the server shut down",
  tenant_suspended: "the organization was suspended",
  tenant_ended: "the organization's end date passed",
  access_ended: "the user's access ended",
};

const INVITE: Words<"invite.refused", "reason"> = {
  unknown: "unknown code",
  used: "already used",
  expired: "expired",
  user_disabled: REFUSED.user_disabled,
  rate_limited: "too many attempts",
  unknown_tenant: REFUSED.unknown_tenant,
  tenant_suspended: REFUSED.tenant_suspended,
  tenant_ended: REFUSED.tenant_ended,
  full: "all seats are used",
  closed: "the code was closed",
  name_taken: "the username is taken",
  quota: "the organization has as many users as it may have",
};

const ACCESS: Words<"access.refused", "reason"> = {
  unknown_model: "no such model",
  not_allowed: "not allowed for this user",
  outside_window: "outside the allowed hours",
  rate: "requests per minute used up",
  streams: "too many requests running",
  endpoint_busy: "all endpoints busy",
  no_token: "the user's own token is missing",
  monthly_limit: "a monthly limit is used up",
};

const GUARD: Words<"guard.blocked", "reason"> = {
  host: "wrong Host header",
  origin: "wrong Origin header",
  csrf: "no anti-forgery header",
};

/** How merged repeats of a refusal are counted, and the words for their reasons. */
const MERGED: Partial<
  Record<AuditKind, [one: string, many: string, reasons?: Record<string, string>]>
> = {
  "login.refused": ["refused sign-in", "refused sign-ins", REFUSED],
  "login.preauth_dropped": [
    "connection dropped before sign-in",
    "connections dropped before sign-in",
    DROPPED,
  ],
  "tunnel.refused": ["refused tunnel request", "refused tunnel requests"],
  "invite.refused": ["refused invite", "refused invites", INVITE],
  "guard.blocked": ["blocked web request", "blocked web requests", GUARD],
  "admin.denied": ["refused admin request", "refused admin requests"],
  "access.refused": ["refused model request", "refused model requests", ACCESS],
};

const SOURCE: Words<"limit.warning", "source"> = {
  policy: "policy block",
  assignment: "provider",
};

const clock = new Intl.DateTimeFormat("en-US", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});

const OBJECTS: Words<"admin.changed" | "token.changed", "object"> = {
  user: "user",
  key: "key",
  group: "group",
  provider: "provider",
  endpoint: "endpoint",
  model: "model",
  price: "prices of",
  policy: "policy",
  setting: "settings",
  tenant: "organization",
  assignment: "assignment",
  seat_invite: "seat code",
  token: "token",
};

/** What a new host did to the provider's user tokens, as the entry of an endpoint has it. */
const NEW_HOST: Record<string, string> = {
  deleted: "deleted, because the host is new",
  "sent to a new host": "sent to the new host",
};

const UNITS = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte"];

/** `?` for what is not a number or, taken as a time, is outside the range of dates. */
const number = (value: unknown, format: (n: number) => string): string =>
  typeof value === "number" && Math.abs(value) <= 8.64e15 ? format(value) : "?";

function bytes(size: number): string {
  let unit = 0;
  for (; size >= 1000 && unit < UNITS.length - 1; unit++) size /= 1000;
  return new Intl.NumberFormat("en-US", {
    style: "unit",
    unit: UNITS[unit],
    maximumFractionDigits: 1,
  }).format(size);
}

function duration(ms: number): string {
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

/**
 * As JSON escapes, the characters that could pass for the text around a value: the quotes of a
 * sentence and invisible characters, such as those that reverse the reading direction.
 */
export const escapeText = (text: string): string =>
  text.replace(/[“”\p{Cf}]/gu, (char) =>
    char
      .split("")
      .map((unit) => `\\u${unit.charCodeAt(0).toString(16).padStart(4, "0")}`)
      .join(""),
  );

/** A detail value as text, by default a short one; what is not a plain value is shown as JSON. */
function show(value: unknown, max = 60): string {
  if (value === null || value === undefined) return "none";
  if (typeof value === "boolean") return value ? "yes" : "no";
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return escapeText(text.length > max ? `${text.slice(0, max)}…` : text);
}

const quote = (value: unknown) => `“${show(value)}”`;

/** For a changed value: cut to the same length, the old and the new one could read the same. */
const whole = (value: unknown) => `“${show(value, Infinity)}”`;

/** The words for a known value, the value itself for one of a newer server. */
const word = (words: Record<string, string>, value: unknown): string =>
  typeof value === "string" && Object.hasOwn(words, value) ? words[value]! : show(value);

const newHost = (value: unknown) => `user tokens of the provider ${word(NEW_HOST, value)}`;

function field(key: string, value: unknown): string {
  if (typeof value === "string") return whole(value);
  if (key === "public_address" && value === null) return "the config file's value";
  if (key === "ends_at" && value !== null) return number(value, formatDate);
  return (key.startsWith("price_") || key === "budget") && typeof value === "number"
    ? formatUsd(value)
    : show(value, Infinity);
}

const isSame = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** An item of a list; an endpoint of a model comes with the name of the model there. */
function item(value: unknown): string {
  if (typeof value !== "object" || value === null) return whole(value);
  const { endpoint, upstream_name } = value as Record<string, unknown>;
  return endpoint === undefined ? whole(value) : `${whole(endpoint)} as ${whole(upstream_name)}`;
}

type AuditedBlock = BlockSettings & { kind: string; name: string };

const title = ({ kind, name }: AuditedBlock) => `${kind} ${whole(name)}`;

function block(before: AuditedBlock | undefined, after: AuditedBlock | undefined): string {
  if (!after) return `removed ${title(before!)}`;
  const changes = describeChanges(before, after);
  const settings = changes.length > 0 ? ` (${changes.join(", ")})` : "";
  if (!before) return `added ${title(after)}${settings}`;
  // A block can be pointed at someone else, who then gets what its links lead to.
  const from = title(before) === title(after) ? "" : `${title(before)} → `;
  return from + title(after) + settings;
}

/** Whom a new policy lets in to what. The keys of its fields are `block <id>` and `link <id> <id>`. */
function grants(policy: Record<string, unknown>): string {
  const keys = Object.keys(policy).map((key) => key.split(" "));
  const links = keys.filter(([type]) => type === "link");
  const at = (id: string | undefined) => policy[`block ${id}`] as AuditedBlock;
  const texts = keys.flatMap(([type, id]) => {
    if (type !== "block" || at(id).kind !== "provider") return [];
    const subjects = links.filter(([, , to]) => to === id).map(([, from]) => title(at(from)));
    const models = at(id).all_models
      ? ["every model"]
      : links.filter(([, from]) => from === id).map(([, , to]) => whole(at(to).name));
    if (subjects.length === 0 || models.length === 0) return [];
    return [`${subjects.join(", ")} may use ${models.join(", ")} of ${whole(at(id).name)}`];
  });
  return texts.length > 0 ? texts.join("; ") : "it lets nobody in";
}

/** What happened to one field; blocks and links of a policy are fields of their own. */
function difference(key: string, before: unknown, after: unknown): string {
  if (key === "api_key") return "API key changed";
  if (key === "token") return "token replaced";
  if (key === "user_tokens") return newHost(after);
  if (key === "members_added" && Array.isArray(after)) return `added ${after.map(item).join(", ")}`;
  if (key === "members_removed" && Array.isArray(after)) {
    return `removed ${after.map(item).join(", ")}`;
  }
  const [type] = key.split(" ");
  if (type === "link") {
    if (before === undefined) return `added link ${whole(after)}`;
    return after === undefined
      ? `removed link ${whole(before)}`
      : `link ${whole(before)} → ${whole(after)}`;
  }
  if (type === "block") return block(before as AuditedBlock, after as AuditedBlock);
  // A description is long, and contact data is not in the log.
  if (["description", "company", "contact", "email", "note"].includes(key)) return `${key} changed`;
  if (Array.isArray(before) && Array.isArray(after)) {
    const missing = (from: unknown[], other: unknown[]) =>
      from.filter((value) => !other.some((o) => isSame(o, value))).map(item);
    const [added, removed] = [missing(after, before), missing(before, after)];
    return [
      key,
      [
        added.length > 0 && `added ${added.join(", ")}`,
        removed.length > 0 && `removed ${removed.join(", ")}`,
      ]
        .filter(Boolean)
        .join(", "),
    ].join(" ");
  }
  return `${key} ${field(key, before)} → ${field(key, after)}`;
}

function changed({ target, detail }: AuditEvent, actor: string): string {
  const before = detail.old as Record<string, unknown> | null | undefined;
  const after = detail.new as Record<string, unknown> | null | undefined;
  const object = [word(OBJECTS, detail.object), target === null ? "" : whole(target)]
    .filter(Boolean)
    .join(" ");
  if (before === null) {
    const admin = after?.is_admin === true ? "admin " : "";
    const created = `${actor} created ${admin}${object}`;
    if (after && detail.object === "policy") {
      return `${created}${after.enabled === false ? " (not enabled)" : ""}: ${grants(after)}`;
    }
    if (after?.published === true) return `${created}, published`;
    const moved = after?.user_tokens === undefined ? "" : `, ${newHost(after.user_tokens)}`;
    return `${created}${after?.api_key ? " with an API key" : ""}${moved}`;
  }
  if (after === null) return `${actor} deleted ${object}`;
  const fields = Object.keys({ ...before, ...after }).map((key) =>
    difference(key, before?.[key], after?.[key]),
  );
  return `${actor} changed ${object}${fields.length === 0 ? "" : `: ${fields.join(", ")}`}`;
}

/** An entry for repeats of a refusal: it names only the source, the reason and since when. */
function merged({ kind, detail, count }: AuditEvent, source: string): string {
  const [one, many, reasons = {}] = (isKnown(kind) ? MERGED[kind] : undefined) ?? [
    `${quote(kind)} event`,
    `${quote(kind)} events`,
  ];
  const since = detail.since === undefined ? "" : ` since ${number(detail.since, clock.format)}`;
  const words = { ...reasons, too_many_sources: "too many sources to list each" };
  const why = detail.reason === undefined ? "" : `: ${word(words, detail.reason)}`;
  return `${formatCount(count)} more ${count === 1 ? one : many}${source}${since}${why}`;
}

export function sentence(event: AuditEvent): string {
  const { kind, detail, target, username, user_id, ip, count } = event;
  const who = username ?? (user_id === null ? null : `user #${user_id}`);
  const by = who === null ? "" : ` by ${who}`;
  const from = ip === null ? "" : ` from ${ip}`;
  if (count > 1 || detail.since !== undefined) return merged(event, by + from);
  if (!isKnown(kind)) {
    const on = target === null ? "" : ` on ${quote(target)}`;
    return `Unrecognised event ${quote(kind)}${by}${on}${from}`;
  }
  const admin = detail.is_admin === true ? "admin " : "";
  const seatCode =
    detail.seat_invite === undefined ? null : `seat code ${quote(detail.seat_invite)}`;
  switch (kind) {
    case "login.accepted": {
      const key = admin && " with an admin key";
      // The server asks the log, which may go back less far.
      const seen =
        detail.new_ip === true
          ? ", an address that the audit log did not have for this key (last 90 days, or less if it is kept for less)"
          : "";
      return `${who} signed in${key}${from}${seen}`;
    }
    case "login.refused":
      return `Refused a sign-in as ${quote(target)}${from}: ${word(REFUSED, detail.reason)}`;
    case "login.burst": {
      const source = detail.by === "username" ? `for ${quote(target)}` : `from ${ip}`;
      return `${number(detail.attempts, formatCount)} refused sign-ins within 10 minutes ${source}`;
    }
    case "login.preauth_dropped":
      return `Dropped a connection${from} before sign-in: ${word(DROPPED, detail.reason)}`;
    case "connection.closed":
      return `${who} disconnected${from} after ${number(detail.duration_ms, duration)} (${number(detail.bytes_in, bytes)} received, ${number(detail.bytes_out, bytes)} sent): ${word(CLOSED, detail.reason)}`;
    case "tunnel.refused": {
      const asked =
        detail.host === undefined
          ? `a ${quote(detail.channel)} channel`
          : `a tunnel to “${show(detail.host)}:${show(detail.port)}”`;
      return `Refused ${who ?? "a client"}${from} ${asked}`;
    }
    case "invite.created":
      if (seatCode) return `${who} created ${seatCode} with ${number(detail.seats, formatCount)} seats`;
      return who === null
        ? `An ${admin}invite for ${quote(target)} was created on the server host`
        : `${who} created an ${admin}invite for ${quote(target)}`;
    case "invite.used":
      return seatCode
        ? `${quote(target)} joined with ${seatCode} of ${show(detail.created_by)}${from}`
        : `An ${admin}invite for ${quote(target)} was used${from}`;
    case "invite.refused": {
      const whom = target === null ? "" : ` for ${quote(target)}`;
      const invite = seatCode ?? (target === null ? "an invite" : `the ${admin}invite`);
      return `Refused ${invite}${whom}${from}: ${word(INVITE, detail.reason)}`;
    }
    case "guard.blocked": {
      const value = detail.value === undefined ? "" : ` ${quote(detail.value)}`;
      return `Blocked a request${by}${from}: ${word(GUARD, detail.reason)}${value}`;
    }
    case "admin.denied": {
      const isOfService = /^\/gatekeeper\/(api\/)?service(\/|$)/.test(String(detail.path));
      const tried = isOfService
        ? "a route of service admins without being one"
        : "an admin route without an admin key";
      return `${who}${from} tried ${tried}: “${show(detail.method)} ${show(detail.path)}”`;
    }
    case "admin.changed":
    case "token.changed":
      // Only a join with a seat code has a key but no user.
      return changed(event, who ?? (event.key_fingerprint === null ? "The server host" : "A seat code"));
    case "access.refused":
      return `Refused ${who}${from} the model ${quote(target)}: ${word(ACCESS, detail.reason)}`;
    case "admin.opened":
      return `${who} opened the admin pages${from}`;
    case "limit.warning":
    case "limit.used_up": {
      const amounts = monthlyAmounts(detail.limit);
      const { unit } = amounts;
      const used = number(detail.used, amounts.used);
      const amount = number(detail.amount, amounts.format);
      const state = STATES[kind === "limit.used_up" ? "used_up" : "warning"].alert.says;
      const isShared = detail.shared !== false;
      const all = detail.source === "assignment" ? "The organization's" : "The group's";
      const owner = isShared ? all : `${who}'s`;
      const cause = isShared && who !== null ? ` after a request${by}` : "";
      return `${owner} monthly ${word(MONTHLY_KINDS, detail.limit)} of the ${word(SOURCE, detail.source)} ${quote(target)} ${state}${cause}: ${used} of ${amount}${unit} used in ${show(detail.month)}`;
    }
    case "audit.purged":
      return `Retention removed ${number(detail.entries, formatCount)} audit entries, up to #${number(detail.anchor, String)}, dated ${number(detail.from, formatDate)} to ${number(detail.to, formatDate)}`;
  }
}
