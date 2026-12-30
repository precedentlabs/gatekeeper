import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { promisify } from "node:util";

import type { Me, Model, Policy, PriceFields, Provider } from "@gatekeeper/shared/api";
import {
  type APIRequestContext,
  test as base,
  expect,
  type Page,
  type PlaywrightWorkerArgs,
} from "@playwright/test";

type Options = {
  /** Whose tunnel `page` and `request` use. */
  tunnel: "EVERYDAY" | "ADMIN" | "SERVICE";
  /** What the test makes the browser report as an error, such as the status of a refused save. */
  expectedErrors: RegExp | null;
};

/** Requests through the tunnel of a key, as a program sends them. */
const through =
  (tunnel: Options["tunnel"]) =>
  async (
    { playwright }: PlaywrightWorkerArgs,
    use: (context: APIRequestContext) => Promise<void>,
  ) => {
    const context = await playwright.request.newContext({ baseURL: process.env[`${tunnel}_URL`] });
    await use(context);
    await context.dispose();
  };

type Tunnels = { everyday: APIRequestContext; service: APIRequestContext };

export const test = base.extend<Options & Tunnels & { noErrors: void }>({
  tunnel: ["ADMIN", { option: true }],
  expectedErrors: [null, { option: true }],
  baseURL: ({ tunnel }, use) => use(process.env[`${tunnel}_URL`]),

  everyday: through("EVERYDAY"),
  service: through("SERVICE"),

  /** Fails a test whose page logs an error, which every violation of the content policy is. */
  noErrors: [
    async ({ page, expectedErrors }, use) => {
      const errors: string[] = [];
      const report = (text: string) => {
        if (!expectedErrors?.test(text)) errors.push(`${page.url()}: ${text}`);
      };
      page.on("console", (message) => {
        if (["error", "warning"].includes(message.type())) report(message.text());
      });
      page.on("pageerror", (error) => report(String(error)));
      await use();
      expect(errors).toEqual([]);
    },
    { auto: true },
  ],
});

/** Calls the management API below `base` as the web UI does, for what a test needs but is not about. */
export const apiAt =
  (base: string) =>
  async <T>(
    request: APIRequestContext,
    method: "GET" | "POST" | "PUT" | "DELETE",
    path: string,
    data?: unknown,
  ): Promise<T> => {
    const headers = { "x-gatekeeper-csrf": "1" };
    const response = await request.fetch(`/gatekeeper/api/${base}${path}`, { method, headers, data });
    // A removal answers without a body.
    const status = method === "DELETE" ? 204 : 200;
    expect(response.status(), `${method} ${path}: ${await response.text()}`).toBe(status);
    return status === 204 ? (undefined as T) : response.json();
  };

/** That of the company's admin. */
export const api = apiAt("admin/");

type Call = typeof api;

/** Adds a provider with one endpoint and one published model, called `${provider}-model`. */
export async function addModel(
  call: Call,
  request: APIRequestContext,
  provider: string,
  base_url: string,
  prices: PriceFields,
): Promise<Model> {
  const { id: provider_id } = await call<Provider>(request, "POST", "providers", {
    ...{ name: provider, per_user_token: false, tokens_on_new_host: null },
  });
  const { id: endpoint_id } = await call<{ id: number }>(request, "POST", "endpoints", {
    ...{ provider_id, name: provider, kind: "vllm", base_url, auth_style: "none", apis: ["chat"] },
    ...{ priority: 0, weight: 1, max_running: null, enabled: true },
  });
  const public_name = `${provider}-model`;
  const model = {
    ...{ provider_id, public_name, display_name: public_name, description: "" },
    endpoints: [{ endpoint_id, upstream_name: public_name }],
  };
  const { id } = await call<Model>(request, "POST", "models", { ...model, published: false });
  await call(request, "PUT", "prices", [{ model_id: id, ...prices }]);
  return call(request, "PUT", `models/${id}`, { ...model, published: true });
}

/**
 * Lets the owner of `user`'s tunnel ask for every model of a provider of the company, up to `budget`
 * micro-USD a month.
 */
export async function grant(
  call: Call,
  admin: APIRequestContext,
  user: APIRequestContext,
  name: string,
  provider_id: number,
  budget: number | null = null,
) {
  const { user_id }: Me = await (await user.get("/gatekeeper/api/me")).json();
  const [from, to] = [randomUUID(), randomUUID()];
  await call(admin, "POST", "policies", {
    ...{ name, timezone: "UTC", enabled: true, sort: 10 },
    blocks: [
      { id: from, kind: "user", user_id, settings: UNLIMITED, x: 0, y: 0 },
      { id: to, kind: "provider", provider_id, settings: { ...UNLIMITED, budget }, x: 320, y: 0 },
    ],
    edges: [{ from, to }],
  });
}

/** Removes what a test has added, if it has come that far. Names are unique: all share one server. */
export async function remove(
  call: Call,
  request: APIRequestContext,
  list: "policies" | "providers",
  name: string,
) {
  for (const found of await call<(Policy | Provider)[]>(request, "GET", list)) {
    if (found.name === name) await call(request, "DELETE", `${list}/${found.id}`);
  }
}

/** The address of the demo's model server, which answers for every model. */
export async function modelServer(call: Call, admin: APIRequestContext): Promise<string> {
  const providers = await call<Provider[]>(admin, "GET", "providers");
  return providers.flatMap((p) => p.endpoints).find((e) => e.name === "gpu-01")!.base_url;
}

/** Runs `gatekeeper join` without a passphrase and returns what it says. */
export async function join(invite: string, dir: string, ...args: string[]): Promise<string> {
  const run = promisify(execFile);
  const metadata = await run("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
    maxBuffer: 1 << 24,
  });
  const gatekeeper = `${JSON.parse(metadata.stdout).target_directory}/debug/gatekeeper`;
  const joining = run(gatekeeper, ["join", invite, "--dir", dir, ...args]);
  joining.child.stdin!.end("\n");
  return (await joining).stdout;
}

/** The ids of the models that a program with this key sees in `/v1/models`. */
export async function modelsOf(request: APIRequestContext): Promise<string[]> {
  const { data } = await (await request.get("/v1/models")).json();
  return data.map(({ id }: { id: string }) => id);
}

/** Policy settings without a limit, for a block that only lets its models through. */
export const UNLIMITED = {
  rpm: null,
  concurrency: null,
  windows: null,
  qos: null,
  budget: null,
  tokens_in: null,
  tokens_out: null,
  all_models: true,
  counting: "per_member",
} as const;

/** Waits until everything on the page has loaded. */
export async function opened(page: Page, title: string) {
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(title);
  await expect(page.getByText("Loading", { exact: true })).toHaveCount(0);
}

export { expect } from "@playwright/test";
