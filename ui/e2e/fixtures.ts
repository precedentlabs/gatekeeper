import { type APIRequestContext, test as base, expect, type Page } from "@playwright/test";

type Options = {
  /** Whose tunnel `page` and `request` use. */
  tunnel: "EVERYDAY" | "ADMIN" | "SERVICE";
  /** What the test makes the browser report as an error, such as the status of a refused save. */
  expectedErrors: RegExp | null;
};

export const test = base.extend<Options & { noErrors: void; everyday: APIRequestContext }>({
  tunnel: ["ADMIN", { option: true }],
  expectedErrors: [null, { option: true }],
  baseURL: ({ tunnel }, use) => use(process.env[`${tunnel}_URL`]),

  /** Requests through the tunnel of the everyday key, as a program sends them. */
  everyday: async ({ playwright }, use) => {
    const context = await playwright.request.newContext({ baseURL: process.env.EVERYDAY_URL });
    await use(context);
    await context.dispose();
  },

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

const API = "/gatekeeper/api/admin/";

/** Calls the management API as the web UI does, for what a test needs but is not about. */
export async function api<T>(
  request: APIRequestContext,
  method: "GET" | "POST" | "PUT" | "DELETE",
  path: string,
  data?: unknown,
): Promise<T> {
  const headers = { "x-gatekeeper-csrf": "1" };
  const response = await request.fetch(API + path, { method, headers, data });
  // A removal answers without a body.
  const status = method === "DELETE" ? 204 : 200;
  expect(response.status(), `${method} ${path}: ${await response.text()}`).toBe(status);
  return status === 204 ? (undefined as T) : response.json();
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
