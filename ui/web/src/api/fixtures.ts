/** Stands in for the server when the dev server runs with `VITE_FIXTURES=1`. Edits last until reload. */
import type {
  AuditPage,
  Group,
  Model,
  Policy,
  PriceFields,
  PriceListing,
  PriceUpdate,
  Provider,
  ProviderToken,
  Settings,
  SettingsUpdate,
  UsageBucket,
  UsageGroup,
  User,
  UserKey,
} from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";

type Item = { id: number | string };
type Body = Record<string, unknown>;
type State = {
  users: User[];
  user_keys: UserKey[];
  groups: Group[];
  providers: Provider[];
  models: Model[];
  prices: PriceListing[];
  policies: Policy[];
  settings: Required<SettingsUpdate>;
};

const state: State = structuredClone(golden);
let nextId = 1000;

/** By provider; the same for every user, like the keys. */
const tokensSetAt = new Map<number, number>();

const providerTokens = (): ProviderToken[] =>
  state.providers
    .filter((provider) => provider.per_user_token)
    .map(({ id, name }) => ({
      provider_id: id,
      provider: name,
      has_access: true,
      set_at: tokensSetAt.get(id) ?? null,
    }));

const NOT_PRICED: PriceFields = {
  price_in: null,
  price_cache_read: null,
  price_cache_write: null,
  price_out: null,
};

const allEndpoints = () => state.providers.flatMap((p) => p.endpoints);

const endpointsOf = (match: (provider: Provider) => boolean) =>
  state.providers.find(match)?.endpoints ?? [];

/** Brings what the server derives in line after a write: the price list, `unpriced`, membership. */
function derive() {
  const priced = new Map(state.prices.map((row) => [`${row.model_id}/${row.endpoint_id}`, row]));
  state.models = state.models.filter((m) => state.providers.some((p) => p.id === m.provider_id));
  state.prices = state.models.flatMap((model) => {
    const provider = state.providers.find((p) => p.id === model.provider_id)!;
    model.endpoints = model.endpoints.filter((e) =>
      provider.endpoints.some((endpoint) => endpoint.id === e.endpoint_id),
    );
    return model.endpoints.map((e) => {
      const { price_in, price_cache_read, price_cache_write, price_out } =
        priced.get(`${model.id}/${e.endpoint_id}`) ?? NOT_PRICED;
      e.unpriced = price_in === null || price_out === null;
      return {
        model_id: model.id,
        endpoint_id: e.endpoint_id,
        public_name: model.public_name,
        published: model.published,
        provider_id: provider.id,
        provider: provider.name,
        endpoint_name: provider.endpoints.find((endpoint) => endpoint.id === e.endpoint_id)!.name,
        upstream_name: e.upstream_name,
        price_in,
        price_cache_read,
        price_cache_write,
        price_out,
        unpriced: e.unpriced,
      };
    });
  });
  for (const group of state.groups) {
    group.user_ids = group.user_ids.filter((id) => state.users.some((user) => user.id === id));
  }
  for (const user of state.users) {
    user.group_ids = state.groups.filter((g) => g.user_ids.includes(user.id)).map((g) => g.id);
  }
}

/** The list a path writes to, and what the server adds to a new item. */
function collection(name: string, body: Body, id?: string): { items: Item[]; added: Body } {
  switch (name) {
    case "users":
      return { items: state.users, added: { enabled: true, created_at: Date.now() } };
    case "keys":
      return {
        items: state.user_keys,
        added: { fingerprint: "SHA512:fixture", created_at: Date.now(), last_used_at: null },
      };
    case "groups":
      return { items: state.groups, added: {} };
    case "providers":
      return { items: state.providers, added: { tokens_missing: [], waiting: 0, endpoints: [] } };
    case "endpoints":
      return {
        items: endpointsOf((p) =>
          id ? p.endpoints.some((e) => String(e.id) === id) : p.id === body.provider_id,
        ),
        added: { has_api_key: false, running: 0, health: "healthy", discovered: [] },
      };
    case "models":
      return { items: state.models, added: {} };
    case "policies":
      return { items: state.policies, added: { version: 1 } };
    default:
      return { items: [], added: {} };
  }
}

/** The fields the server keeps differently from how they were sent. */
function stored(name: string, id: Item["id"], { api_key, ...body }: Body): Body {
  if (name === "endpoints" && api_key !== undefined) body.has_api_key = api_key !== null;
  if (name === "policies" && typeof body.version === "number") body.version += 1;
  if (name === "users") {
    for (const group of state.groups) {
      group.user_ids = group.user_ids.filter((user) => user !== id);
      if ((body.group_ids as number[]).includes(group.id)) group.user_ids.push(id as number);
    }
  }
  return body;
}

function savePrices(rows: PriceUpdate[]) {
  for (const row of rows) {
    const listing = state.prices.find(
      (l) => l.model_id === row.model_id && l.endpoint_id === row.endpoint_id,
    );
    if (listing) Object.assign(listing, row);
  }
}

/** A deterministic day and night pattern with idle hours, over the range that was asked for. */
function usage(params: URLSearchParams): UsageBucket[] {
  const groups: Record<UsageGroup, string[]> = {
    user: state.users.map((u) => u.username),
    model: state.models.map((m) => m.public_name),
    provider: state.providers.map((p) => p.name),
  };
  const group = params.get("group_by") as UsageGroup | null;
  const keys = group ? groups[group] : [null];
  const step = params.get("bucket") === "day" ? 86_400_000 : 3_600_000;
  const [row] = golden.my_usage;
  const buckets: UsageBucket[] = [];
  const first = Math.ceil(Number(params.get("from")) / step) * step;
  for (let ts = first; ts < Number(params.get("to")); ts += step) {
    keys.forEach((key, i) => {
      const load = Math.max(0, Math.round(10 * Math.sin(ts / 14_400_000 + i) + 6 - 2 * i)) / 10;
      if (load === 0) return;
      const scaled = Object.entries(row!).map(([name, n]) => [name, Math.round((n ?? 0) * load)]);
      buckets.push({ ...(Object.fromEntries(scaled) as UsageBucket), ts, key });
    });
  }
  return buckets;
}

/** Smaller than the server's page, so that loading older entries can be tried. */
const AUDIT_PAGE_SIZE = 10;

/** The fixture entries moved up to now. `?all-clear` on the page address drops every warning. */
function auditPage(params: URLSearchParams): AuditPage {
  const shift = Date.now() - golden.access_review.generated_at;
  const allClear = new URLSearchParams(globalThis.location?.search).has("all-clear");
  const is = (name: string, value: unknown) =>
    !params.has(name) || params.get(name) === String(value);
  const matching = golden.audit_page.events
    .map((event) => ({ ...event, ts: event.ts + shift }))
    .filter(
      (event) =>
        !(allClear && event.severity === "warning") &&
        is("kind", event.kind) &&
        is("severity", event.severity) &&
        is("user_id", event.user_id) &&
        is("ip", event.ip) &&
        event.ts >= Number(params.get("from") ?? 0) &&
        event.ts < Number(params.get("to") ?? Infinity) &&
        event.id < Number(params.get("before") ?? Infinity),
    );
  const events = matching.slice(0, AUDIT_PAGE_SIZE);
  return { events, next_before: matching.length > events.length ? events.at(-1)!.id : null };
}

/** A shorter period leaves more entries for the next purge to remove. */
function settings(update: Required<SettingsUpdate>): Settings {
  const { audit_retention_days, usage_retention_days } = update;
  const stored = golden.settings;
  const older = (count: number, was: number, days: number, perDay: number) =>
    Math.max(0, count + (was - days) * perDay);
  return {
    ...stored,
    ...update,
    audit_next_purge: older(
      stored.audit_next_purge,
      stored.audit_retention_days,
      audit_retention_days,
      23,
    ),
    usage_next_purge: older(
      stored.usage_next_purge,
      stored.usage_retention_days,
      usage_retention_days,
      310,
    ),
  };
}

function changeToken(method: string, providerId: number): unknown {
  if (method === "POST") return golden.token_check;
  if (method === "DELETE") {
    tokensSetAt.delete(providerId);
    return undefined;
  }
  tokensSetAt.set(providerId, Date.now());
  return providerTokens().find((token) => token.provider_id === providerId);
}

function read(path: string, params: URLSearchParams): unknown {
  if (path.endsWith("/tokens")) return providerTokens();
  switch (path) {
    case "me":
      return golden.me;
    case "me/models":
      return golden.my_models;
    case "me/keys":
      return state.user_keys;
    case "me/usage":
    case "admin/usage":
      return usage(params);
    case "admin/prices":
      return state.prices;
    case "admin/audit":
      return auditPage(params);
    case "admin/access-review":
      return { ...golden.access_review, generated_at: Date.now() };
    case "admin/settings":
      return settings(
        params.size === 0
          ? state.settings
          : {
              ...state.settings,
              audit_retention_days: Number(params.get("audit_retention_days")),
              usage_retention_days: Number(params.get("usage_retention_days")),
            },
      );
    default:
      return collection(path.split("/").at(-1)!, {}).items;
  }
}

function change(method: string, path: string, body: Body): unknown {
  if (path === "admin/settings") {
    Object.assign(state.settings, body);
    return settings(state.settings);
  }
  if (path === "admin/prices") {
    savePrices(body as unknown as PriceUpdate[]);
    derive();
    return state.prices;
  }
  const providerId = /\/tokens\/(\d+)/.exec(path)?.[1];
  if (providerId) return changeToken(method, Number(providerId));
  const segments = path.split("/");
  const last = segments.at(-1)!;
  if (last === "invites") return golden.invite_created;
  if (last === "test") return golden.endpoint_test;
  if (last === "discover") return allEndpoints().find((e) => String(e.id) === segments.at(-2));
  if (method === "POST") {
    const { items, added } = collection(last, body);
    const id = last === "policies" ? crypto.randomUUID() : nextId++;
    const item = { ...added, ...stored(last, id, body), id };
    items.push(item);
    derive();
    return item;
  }
  const name = segments.at(-2)!;
  const { items } = collection(name, body, last);
  const index = items.findIndex((item) => String(item.id) === last);
  const item = items[index]!;
  if (method === "DELETE") items.splice(index, 1);
  else Object.assign(item, stored(name, item.id, body));
  derive();
  return method === "DELETE" ? undefined : item;
}

export function respond(url: string, init: RequestInit): Response {
  const [path = "", query] = url.split("?");
  const method = init.method ?? "GET";
  const body = init.body ? (JSON.parse(init.body as string) as Body) : {};
  const result =
    method === "GET" ? read(path, new URLSearchParams(query)) : change(method, path, body);
  return result === undefined ? new Response(null, { status: 204 }) : Response.json(result);
}
