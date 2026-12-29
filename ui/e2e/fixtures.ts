import { type APIRequestContext, test as base, expect, type Page } from "@playwright/test";

type Options = {
  /** Whose tunnel `page` and `request` use. */
  tunnel: "EVERYDAY" | "ADMIN";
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
  method: "GET" | "POST" | "PUT",
  path: string,
  data?: unknown,
): Promise<T> {
  const headers = { "x-gatekeeper-csrf": "1" };
  const response = await request.fetch(API + path, { method, headers, data });
  expect(response.status(), `${method} ${path}: ${await response.text()}`).toBe(200);
  return response.json();
}

/** Waits until everything on the page has loaded. */
export async function opened(page: Page, title: string) {
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(title);
  await expect(page.getByText("Loading", { exact: true })).toHaveCount(0);
}

export { expect } from "@playwright/test";
