/** The endpoint form as typed, and the kind table of docs/design.md step 3 that fills it. */
import type {
  Api,
  AuthStyle,
  Endpoint,
  EndpointUpdate,
  Kind,
  Provider,
} from "@gatekeeper/shared/api";

export const APIS: Api[] = ["chat", "completions", "responses", "messages", "embeddings", "rerank"];

type KindSpec = {
  label: string;
  base_url: string;
  auth_style: AuthStyle;
  apis: Api[];
  /** A bearer token exactly when there is a key. */
  keyOptional?: boolean;
};

const selfHosted = (label: string): KindSpec => ({
  label,
  base_url: "",
  auth_style: "none",
  apis: APIS,
  keyOptional: true,
});

export const KINDS: Record<Kind, KindSpec> = {
  openai: {
    label: "OpenAI",
    base_url: "https://api.openai.com/v1",
    auth_style: "bearer",
    apis: ["chat", "completions", "responses", "embeddings"],
  },
  anthropic: {
    label: "Anthropic",
    base_url: "https://api.anthropic.com/v1",
    auth_style: "x-api-key",
    apis: ["messages"],
  },
  vllm: selfHosted("vLLM"),
  sglang: selfHosted("SGLang"),
  llamacpp: selfHosted("llama.cpp"),
  custom: { label: "Custom", base_url: "", auth_style: "none", apis: [] },
};

export type EndpointForm = {
  name: string;
  kind: Kind;
  base_url: string;
  /** Write-only; empty keeps a stored key. */
  api_key: string;
  remove_key: boolean;
  auth_style: AuthStyle;
  apis: Api[];
  priority: string;
  weight: string;
  /** Empty is unlimited. */
  max_running: string;
  enabled: boolean;
};

export function newForm(kind: Kind, name: string): EndpointForm {
  const { base_url, auth_style, apis } = KINDS[kind];
  return {
    name,
    kind,
    base_url,
    api_key: "",
    remove_key: false,
    auth_style,
    apis,
    priority: "0",
    weight: "1",
    max_running: "",
    enabled: true,
  };
}

export function formOf(endpoint: Endpoint): EndpointForm {
  return {
    name: endpoint.name,
    kind: endpoint.kind,
    base_url: endpoint.base_url,
    api_key: "",
    remove_key: false,
    auth_style: endpoint.auth_style,
    apis: endpoint.apis,
    priority: String(endpoint.priority),
    weight: String(endpoint.weight),
    max_running: endpoint.max_running === null ? "" : String(endpoint.max_running),
    enabled: endpoint.enabled,
  };
}

/** Changes the key fields; where the key is optional, authentication follows it. */
export function withKey(
  form: EndpointForm,
  change: Partial<Pick<EndpointForm, "api_key" | "remove_key">>,
  stored: boolean,
): EndpointForm {
  const next = { ...form, ...change };
  if (!KINDS[next.kind].keyOptional) return next;
  const keyed = next.api_key !== "" || (stored && !next.remove_key);
  if (!keyed) return { ...next, auth_style: "none" };
  // Only `none` is replaced: a chosen `x-api-key` stays.
  return next.auth_style === "none" ? { ...next, auth_style: "bearer" } : next;
}

/**
 * Sets the kind and what its row of the table fills; a typed address outlives the change unless the
 * new kind has its own.
 */
export function withKind(form: EndpointForm, kind: Kind, stored: boolean): EndpointForm {
  const { base_url, auth_style, apis } = KINDS[kind];
  const typed = form.base_url === KINDS[form.kind].base_url ? "" : form.base_url;
  return withKey(
    { ...form, kind, auth_style, apis, base_url: base_url || typed },
    {},
    stored,
  );
}

/**
 * Whether `typed` is a URL with another scheme, host or port than `saved`. The server does not let a
 * stored key follow there (docs/design.md step 3).
 */
export function changesOrigin(saved: string, typed: string): boolean {
  return URL.canParse(typed) && new URL(typed).origin !== new URL(saved).origin;
}

/**
 * Whether `typed` is a URL at a scheme, host and port that no endpoint of the provider has. Saving
 * an endpoint there affects the stored user tokens (docs/design.md step 2).
 */
export function isNewHost({ endpoints }: Provider, typed: string): boolean {
  return URL.canParse(typed) && endpoints.every((e) => changesOrigin(e.base_url, typed));
}

/** What is sent; `api_key` is left out to keep the stored key and `null` to remove it. */
export function toUpdate({ api_key, remove_key, ...form }: EndpointForm): EndpointUpdate {
  return {
    ...form,
    priority: Number(form.priority),
    weight: Number(form.weight),
    max_running: form.max_running === "" ? null : Number(form.max_running),
    ...(api_key !== "" ? { api_key } : remove_key && { api_key: null }),
  };
}
