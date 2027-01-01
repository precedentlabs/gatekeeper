/**
 * JSON of the management API under `/gatekeeper/api`. The server's side is the serde types of
 * `crates/gatekeeper/src/api/*.rs` and `crates/gatekeeper/src/store/*.rs`.
 * Times are unix milliseconds, prices integer micro-USD, costs integer nano-USD. Writes answer with
 * the stored resource, deletes with 204.
 */

export type ApiErrorBody = {
  error: {
    message: string;
    type: string;
    param: null;
    code: string;
    /** `invalid_policy`: the offending block. */
    block_id?: string;
    /** `invalid_price`: the offending row. */
    model_id?: number;
  };
};

// Own account: /me, /me/models, /me/usage, /me/keys, /me/tokens

export type Me = {
  /** `admin`: with an admin key. `service`: a service admin, who has no `organization`. */
  role: "user" | "admin" | "service";
  user_id: number;
  username: string;
  display_name: string;
  key_id: number;
  organization: { slug: string; name: string } | null;
};

export type LimitUse = { limit: number; used: number };

/** Who goes first when all endpoints are full. */
export type Qos = "high" | "normal" | "low";

/** One way to reach a model. `null` for `rpm` or `concurrency` means unlimited. */
export type PathLimits = {
  policy: string;
  rpm: LimitUse | null;
  concurrency: LimitUse | null;
  open_now: boolean;
  opens_at: number | null;
  qos: Qos;
};

export type MyModel = {
  id: number;
  public_name: string;
  display_name: string;
  description: string;
  provider: string;
  paths: PathLimits[];
};

// User tokens: /me/tokens, /admin/users/{id}/tokens, for providers with `per_user_token`

/** No answer holds the token itself. */
export type ProviderToken = {
  provider_id: number;
  provider: string;
  /** A policy lets the user reach a published model of the provider. */
  has_access: boolean;
  /** `null` without a usable token. */
  set_at: number | null;
};

export type TokenInput = { token: string };

/** What the provider says to the stored token now; `unknown` when it does not tell. */
export type TokenCheck = { outcome: "accepted" | "refused" | "unknown" };

// Usage: /me/usage, /admin/usage

/** `key` names the user, model or provider of a grouped report and is `null` otherwise. */
export type UsageBucket = {
  ts: number;
  key: string | null;
  requests: number;
  tok_in: number;
  tok_cache_read: number;
  tok_cache_write: number;
  tok_out: number;
  cost_nusd: number;
  /** Sum of the time requests waited for a free endpoint. */
  queued_ms: number;
};

export type UsageQuery = { from: number; to: number; bucket: "hour" | "day" };

export type UsageGroup = "user" | "model" | "provider";

// Users: /admin/users, /admin/users/{id}/keys, /admin/users/{id}/invites

export type User = {
  id: number;
  username: string;
  display_name: string;
  enabled: boolean;
  created_at: number;
  /** From then on the user counts as disabled; `null` is no end. */
  ends_at: number | null;
  group_ids: number[];
};

export type UserCreate = Pick<User, "username" | "display_name" | "ends_at" | "group_ids">;

/** The username is fixed: it is the SSH user name in every issued profile. */
export type UserUpdate = Pick<User, "display_name" | "enabled" | "ends_at" | "group_ids">;

export type UserKey = {
  id: number;
  name: string;
  fingerprint: string;
  is_admin: boolean;
  created_at: number;
  last_used_at: number | null;
};

export type UserKeyUpdate = Pick<UserKey, "name" | "is_admin">;

export type UserKeyCreate = UserKeyUpdate & { public_key: string };

export type InviteCreate = { is_admin: boolean };

/** The invite text is returned only here. */
export type InviteCreated = { invite: string; expires_at: number };

// Groups: /admin/groups

export type Group = { id: number; name: string; user_ids: number[] };

export type GroupInput = Omit<Group, "id">;

export type GroupUpdate = { name: string; add_user_ids: number[]; remove_user_ids: number[] };

// Providers: /admin/providers, /admin/endpoints

export type Api = "chat" | "completions" | "responses" | "messages" | "embeddings" | "rerank";

export type Kind = "openai" | "anthropic" | "vllm" | "sglang" | "llamacpp" | "custom";

export type AuthStyle = "bearer" | "x-api-key" | "none";

export type Endpoint = {
  id: number;
  provider_id: number;
  name: string;
  kind: Kind;
  base_url: string;
  has_api_key: boolean;
  auth_style: AuthStyle;
  apis: Api[];
  priority: number;
  weight: number;
  enabled: boolean;
  /** Requests served at once; `null` is unlimited. */
  max_running: number | null;
  running: number;
  health: "healthy" | "unhealthy";
  discovered: { upstream_name: string; last_seen: number }[];
};

/** An omitted `api_key` keeps the stored one, `null` clears it. */
export type EndpointUpdate = Omit<
  Endpoint,
  "id" | "provider_id" | "has_api_key" | "running" | "health" | "discovered"
> & { api_key?: string | null };

export type EndpointCreate = EndpointUpdate & Pick<Endpoint, "provider_id">;

/** `status` is `null` when the endpoint did not answer. */
export type EndpointTest = {
  reachable: boolean;
  status: number | null;
  /** Not asked: the organization may use public addresses only, and the endpoint has none. */
  not_public: boolean;
  duration_ms: number;
};

/** `waiting` counts requests queued because every usable endpoint is full. */
export type Provider = {
  id: number;
  name: string;
  /** Requests carry each user's own token instead of the endpoints' API keys. */
  per_user_token: boolean;
  /** `null` until the switch is first turned on; never changes after that. */
  tokens_on_new_host: OnNewHost | null;
  /** Enabled users who may use its models but have no usable token, by username. */
  tokens_missing: { user_id: number; username: string }[];
  waiting: number;
  endpoints: Endpoint[];
};

/** What an endpoint saved at a new scheme, host or port does to the stored user tokens. */
export type OnNewHost = "delete" | "keep";

export type ProviderInput = Pick<Provider, "name" | "per_user_token" | "tokens_on_new_host">;

// Models: /admin/models. Prices are written only through /admin/prices.

export type ModelEndpoint = { endpoint_id: number; upstream_name: string };

export type Model = PriceFields & {
  id: number;
  provider_id: number;
  public_name: string;
  display_name: string;
  description: string;
  published: boolean;
  /** Input or output has no price, so the reported cost is too low. */
  unpriced: boolean;
  endpoints: ModelEndpoint[];
};

export type ModelUpdate = Pick<
  Model,
  "public_name" | "display_name" | "description" | "published" | "endpoints"
>;

export type ModelCreate = ModelUpdate & Pick<Model, "provider_id">;

// Prices: /admin/prices

/** Micro-USD per 1M tokens; `null` is not priced, `0` is free. */
export type PriceFields = {
  price_in: number | null;
  price_cache_read: number | null;
  price_cache_write: number | null;
  price_out: number | null;
};

export type PriceUpdate = PriceFields & { model_id: number };

// Policies: /admin/policies. The exact serde shape of `gk_policy::Policy`.

/** `null` on a block means inherit. */
export type Limit = number | "unlimited";

export type Weekday = "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";

/** `HH:MM`; `to <= from` crosses midnight and belongs to the start day. */
export type TimeWindow = { days: Weekday[]; from: string; to: string };

export type BlockSettings = {
  rpm: Limit | null;
  concurrency: Limit | null;
  windows: "any" | TimeWindow[] | null;
  qos: Qos | null;
  /** Per calendar month in the timezone of the policy; micro-USD. */
  budget: Limit | null;
  /** Per calendar month, with those read from and written to the cache. */
  tokens_in: Limit | null;
  /** Per calendar month. */
  tokens_out: Limit | null;
  /** Provider blocks only. */
  all_models: boolean;
  /** Group blocks only. */
  counting: "per_member" | "shared";
};

export type BlockTarget =
  | { kind: "user"; user_id: number }
  | { kind: "group"; group_id: number }
  | { kind: "provider"; provider_id: number }
  | { kind: "model"; model_id: number };

/** `id` is a UUID made by the editor; it stays stable because running counters are kept by it. */
export type Block = { id: string; settings: BlockSettings; x: number; y: number } & BlockTarget;

export type Edge = { from: string; to: string };

/** A `PUT` sends the `version` it was loaded with; a stale one is 409 `policy_changed`. */
export type Policy = {
  id: string;
  name: string;
  timezone: string;
  enabled: boolean;
  sort: number;
  version: number;
  blocks: Block[];
  edges: Edge[];
};

export type PolicyCreate = Omit<Policy, "id" | "version">;

// Audit log: /admin/audit, /admin/audit.jsonl

export type Severity = "info" | "warning";

/**
 * Repeats of a refusal from one source are merged: an entry with `since` (ms, start of the 60 s)
 * stands for `count` further refusals, has no `target` or `conn_id` and only `reason` and `since`
 * in `detail`.
 */
export type MergedDetail = { reason: string; since: number };

/** The merged entry that all further sources of a kind share once too many are being counted. */
export type TooManySources = { reason: "too_many_sources"; since: number };

/** The changed fields: `old` is `null` for a creation, `new` for a deletion. */
type Changes = { old: Record<string, unknown> | null; new: Record<string, unknown> | null };

/**
 * `detail` of each event kind. Time, actor, key fingerprint, connection id and IP are fields of the
 * event itself. `target` names what the event is about: the attempted username of `login.refused`,
 * the username of a `login.burst` counted by username, the invited user of `invite.*`, the changed
 * object of `admin.changed`, the `<username>/<provider>` of `token.changed`, the requested model
 * of `access.refused` and the policy block or provider of `limit.*`; otherwise it is `null`.
 */
export type AuditDetails = {
  "login.accepted": { client_version: string; is_admin: boolean; new_ip: boolean };
  /** `key_fingerprint` is the offered key. */
  "login.refused":
    | {
        reason:
          | "unknown_key"
          | "wrong_user"
          | "user_disabled"
          | "too_many_connections"
          | "unknown_tenant"
          | "tenant_suspended"
          | "tenant_ended"
          | "access_ended"
          | "tenant_connections"
          | "not_an_admin_key";
        since?: number;
      }
    | TooManySources;
  "login.burst": { by: "ip" | "username"; attempts: number };
  "login.preauth_dropped":
    { reason: "timeout" | "ip_limit" | "total_limit"; since?: number } | TooManySources;
  "connection.closed": {
    reason:
      | "client"
      | "keepalive"
      | "disabled"
      | "key_removed"
      | "shutdown"
      | "tenant_suspended"
      | "tenant_ended"
      | "access_ended";
    duration_ms: number;
    /** Received from and sent to the client. */
    bytes_in: number;
    bytes_out: number;
  };
  /** `channel` is the SSH channel or request type; `host` and `port` only for a TCP forward. */
  "tunnel.refused": { channel: string; host?: string; port?: number } | MergedDetail;
  /**
   * The actor is the creating admin; none for `gatekeeper invite` on the server host. The entry of a
   * seat code has no target, but the code's id and what it gives.
   */
  "invite.created": {
    is_admin: boolean;
    seat_invite?: number;
    seats?: number;
    expires_at?: number;
    access_ends_at?: number | null;
    groups?: string[];
  };
  /** `key_fingerprint` is the joining key; the last two name the seat code and who created it. */
  "invite.used": { is_admin: boolean; seat_invite?: number; created_by?: string | null };
  /** `is_admin` only when the code names an invite, the last two only for a seat code. */
  "invite.refused":
    | {
        reason:
          | "unknown"
          | "used"
          | "expired"
          | "user_disabled"
          | "rate_limited"
          | "unknown_tenant"
          | "tenant_suspended"
          | "tenant_ended"
          | "full"
          | "closed"
          | "name_taken"
          | "quota";
        is_admin?: boolean;
        since?: number;
        seat_invite?: number;
        created_by?: string | null;
      }
    | TooManySources;
  /** `value` is the refused `Host` or `Origin`. */
  "guard.blocked":
    { reason: "host" | "origin" | "csrf"; value?: string; since?: number } | TooManySources;
  "admin.denied": { method: string; path: string } | MergedDetail;
  /** An API key and the contact fields of a tenant appear only as `"changed"` in `new`. */
  "admin.changed": Changes & {
    object:
      | "user"
      | "key"
      | "group"
      | "provider"
      | "endpoint"
      | "model"
      | "price"
      | "policy"
      | "setting"
      | "tenant"
      | "assignment"
      | "seat_invite";
  };
  /** Written by admins and users. A token appears only as `token: "set"` or `"changed"`. */
  "token.changed": Changes & { object: "token" };
  "access.refused":
    | {
        reason:
          | "unknown_model"
          | "not_allowed"
          | "outside_window"
          | "rate"
          | "streams"
          | "endpoint_busy"
          | "no_token"
          | "monthly_limit";
        since?: number;
      }
    | TooManySources;
  /** How many entries retention removed, the times of the first and last, and the id of the last. */
  "audit.purged": { entries: number; from: number; to: number; anchor: number };
  /** A service admin opened the tenant's admin pages. */
  "admin.opened": Record<string, never>;
  "limit.warning": LimitDetail;
  "limit.used_up": LimitDetail;
};

export type AuditKind = keyof AuditDetails;

/** A charge crossed the warning level or the limit. */
type LimitDetail = {
  limit: MonthlyLimit["kind"];
  source: MonthlyLimit["source"];
  /** `false`: only the actor's own count is meant, else that of everyone who shares the limit. */
  shared: boolean;
  /** The limit, and `used` of it: micro-USD for `budget`, else tokens. */
  amount: number;
  used: number;
  /** `YYYY-MM`. */
  month: string;
};

/** A newer server may send kinds and `detail` keys this build does not know. */
export type AuditEvent = {
  id: number;
  ts: number;
  severity: Severity;
  kind: string;
  user_id: number | null;
  username: string | null;
  key_fingerprint: string | null;
  conn_id: number | null;
  ip: string | null;
  target: string | null;
  detail: Record<string, unknown>;
  /** How many occurrences the entry stands for; repeated refusals are counted together. */
  count: number;
  hash: string;
};

/** Newest first. `next_before` is the `before` of the next older page. */
export type AuditPage = { events: AuditEvent[]; next_before: number | null };

// Settings: /admin/settings, /service/settings

/**
 * The periods are days, 30 to 3650. `warn_percent` (1 to 99) is from how many percent of a policy's
 * monthly limit on to warn. A `PUT` changes only the fields it is sent.
 */
export type SettingsUpdate = Partial<{
  audit_retention_days: number;
  usage_retention_days: number;
  warn_percent: number;
}>;

/**
 * `*_next_purge` counts the entries the next daily purge removes with these periods. A `GET` with
 * every period as a query parameter previews them without saving.
 */
export type Settings = Required<SettingsUpdate> & {
  audit_next_purge: number;
  usage_next_purge: number;
};

/**
 * Those of the service. `public_address` is the `host:port` written into new invites of every
 * organization, `null` for the config file's value.
 */
export type ServiceSettingsUpdate = Partial<{
  public_address: string | null;
  audit_retention_days: number;
}>;

export type ServiceSettings = Required<ServiceSettingsUpdate> & {
  config_public_address: string;
  audit_next_purge: number;
};

// Access review: /admin/access-review, /admin/access-review.csv

export type AccessKey = {
  name: string;
  fingerprint: string;
  is_admin: boolean;
  created_at: number;
  last_used_at: number | null;
  /** Unused for 90 days. */
  stale: boolean;
};

/** One reachable model with the policy and block that grant it. `null` limits are unlimited. */
export type AccessModel = {
  public_name: string;
  provider: string;
  via: "user" | "group";
  policy: string;
  block_id: string;
  rpm: number | null;
  concurrency: number | null;
  /** Of a calendar month; the budget in micro-USD. */
  budget: number | null;
  tokens_in: number | null;
  tokens_out: number | null;
  /** The allowed hours in words, such as `always` or `mon-fri 08:00-18:00 Europe/Berlin`. */
  windows: string;
  qos: Qos;
  /** The provider requires a token of the user's own, and there is no usable one. */
  token_missing: boolean;
};

export type AccessUser = {
  user_id: number;
  username: string;
  display_name: string;
  enabled: boolean;
  groups: string[];
  last_login: number | null;
  keys: AccessKey[];
  models: AccessModel[];
};

export type AccessReview = { generated_at: number; users: AccessUser[] };

// Tenants: /service/tenants

export type TenantUpdate = {
  name: string;
  company: string;
  contact: string;
  email: string;
  note: string;
  ends_at: number | null;
  max_users: Limit;
  max_connections: Limit;
  max_providers: Limit;
  /** Own providers are reached at public addresses only. */
  public_only: boolean;
};

export type TenantCreate = TenantUpdate & { slug: string };

export type Tenant = TenantUpdate & {
  /** Changed only by `PUT /service/tenants/{slug}/suspended`. */
  suspended: boolean;
  id: number;
  slug: string;
  created_at: number;
  /** `unavailable`: not served, because its database cannot be used. */
  status: "active" | "suspended" | "ended" | "unavailable";
  /** null, like `providers`: not countable now. */
  users: number | null;
  connections: number;
  providers: number | null;
};

// Assignments of global providers: /service/tenants/{slug}/assignments

/** `budget` is micro-USD. */
export type AssignmentInput = {
  models: "all" | number[];
  rpm: Limit;
  concurrency: Limit;
  budget: Limit;
  tokens_in: Limit;
  tokens_out: Limit;
  class: Qos;
  warn_percent: number;
};

export type Assignment = AssignmentInput & {
  tenant: string;
  provider_id: number;
  provider: string;
  monthly: MonthlyLimit[];
};

// Monthly limits: /me/budgets

/**
 * `id` is stable: `<block>:<user|group>:<id>:<kind>` or `assignment:<provider_id>:<kind>`, with the
 * provider's id in the realm that is asked. `limit` and `used` are micro-USD for `budget`, else tokens.
 */
export type MonthlyLimit = {
  id: string;
  source: "policy" | "assignment";
  name: string;
  kind: "budget" | "tokens_in" | "tokens_out";
  shared: boolean;
  limit: number;
  used: number;
  month: string;
  resets_at: number;
  warn_percent: number;
  state: "ok" | "warning" | "used_up";
};

// Global providers as a tenant admin sees them: /admin/assigned-providers

/** The ids are the tenant's, as policies use them. */
export type AssignedProvider = {
  id: number;
  name: string;
  assigned: boolean;
  health: "healthy" | "unhealthy";
  rpm: LimitUse | null;
  concurrency: LimitUse | null;
  monthly: MonthlyLimit[];
  models: (PriceFields & {
    id: number;
    public_name: string;
    display_name: string;
    description: string;
    /** None of a model that is not assigned. */
    apis: Api[];
    assigned: boolean;
    /** An own model of the same public name wins. */
    hidden_by_own: boolean;
  })[];
};

// Seat invites: /admin/seat-invites

/** Answered with `InviteCreated`. */
export type SeatInviteCreate = {
  seats: number;
  expires_at: number;
  access_ends_at: number | null;
  group_ids: number[];
};

export type SeatInvite = SeatInviteCreate & {
  id: number;
  used: number;
  created_at: number;
  created_by: string | null;
  closed_at: number | null;
  joined: { username: string; joined_at: number; deleted: boolean }[];
};

// Invoices: /service/invoices

export type InvoiceRow = {
  tenant_id: number;
  tenant: string;
  name: string;
  provider: string;
  model: string;
  requests: number;
  estimated: number;
  tok_in: number;
  tok_cache_read: number;
  tok_cache_write: number;
  tok_out: number;
  cost_nusd: number;
};
