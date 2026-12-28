/**
 * JSON of the management API under `/gatekeeper/api`; mirrors `crates/gatekeeper/src/api/*.rs`.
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
    endpoint_id?: number;
  };
};

// Own account: /me, /me/models, /me/usage, /me/keys

export type Me = {
  user_id: number;
  username: string;
  display_name: string;
  is_admin_key: boolean;
  key_id: number;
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
  group_ids: number[];
};

export type UserCreate = Pick<User, "username" | "display_name" | "group_ids">;

/** The username is fixed: it is the SSH user name in every issued profile. */
export type UserUpdate = Pick<User, "display_name" | "enabled" | "group_ids">;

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
export type EndpointTest = { reachable: boolean; status: number | null; duration_ms: number };

/** `waiting` counts requests queued because every usable endpoint is full. */
export type Provider = { id: number; name: string; waiting: number; endpoints: Endpoint[] };

export type ProviderInput = Pick<Provider, "name">;

// Models: /admin/models. Prices are written only through /admin/prices.

export type ModelEndpoint = { endpoint_id: number; upstream_name: string; unpriced: boolean };

export type Model = {
  id: number;
  provider_id: number;
  public_name: string;
  display_name: string;
  description: string;
  published: boolean;
  endpoints: ModelEndpoint[];
};

export type ModelUpdate = Omit<Model, "id" | "provider_id" | "endpoints"> & {
  endpoints: Omit<ModelEndpoint, "unpriced">[];
};

export type ModelCreate = ModelUpdate & Pick<Model, "provider_id">;

// Prices: /admin/prices

/** Micro-USD per 1M tokens; `null` is not priced, `0` is free. */
export type PriceFields = {
  price_in: number | null;
  price_cache_read: number | null;
  price_cache_write: number | null;
  price_out: number | null;
};

export type PriceListing = PriceFields & {
  model_id: number;
  endpoint_id: number;
  public_name: string;
  published: boolean;
  provider_id: number;
  provider: string;
  endpoint_name: string;
  upstream_name: string;
  unpriced: boolean;
};

export type PriceUpdate = PriceFields & { model_id: number; endpoint_id: number };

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
