import type { Provider } from "@gatekeeper/shared/api";
import type { Locator } from "@playwright/test";

import { api, expect, opened, test } from "../fixtures";

const USER_PAGES = [
  ["", "Overview"],
  ["models", "Models"],
  ["connect", "Connect"],
  ["keys", "Keys"],
] as const;

const ADMIN_PAGES = [
  ["admin/security", "Security"],
  ["admin/access-review", "Access review"],
  ["admin/dashboard", "Dashboard"],
  ["admin/users", "Users"],
  ["admin/groups", "Groups"],
  ["admin/providers", "Providers"],
  ["admin/prices", "Prices"],
  ["admin/policies", "Policies"],
  ["admin/usage", "Usage"],
  ["admin/settings", "Settings"],
] as const;

const SERVICE_PAGES = [
  ["service/tenants", "Tenants"],
  ["service/providers", "Providers"],
  ["service/prices", "Prices"],
  ["service/invoices", "Invoices"],
  ["service/users", "Service admins"],
  ["service/security", "Security"],
  ["service/settings", "Settings"],
] as const;

/** Every control has a name that a screen reader can say. */
async function expectNames(part: Locator) {
  const roles = "button|checkbox|combobox|dialog|group|link|option|searchbox|spinbutton|switch|textbox";
  const nameless = new RegExp(`^\\s*- (${roles})(:| \\[|$)`);
  const tree = await part.ariaSnapshot();
  expect(tree.split("\n").filter((line) => nameless.test(line))).toEqual([]);
}

for (const [where, tunnel, pages] of [
  ["with the everyday key", "EVERYDAY", USER_PAGES],
  ["with the admin key", "ADMIN", ADMIN_PAGES],
  ["with the service key", "SERVICE", SERVICE_PAGES],
  [
    "in an organization opened by a service admin",
    "SERVICE",
    ADMIN_PAGES.map(([path, title]) => [`service/tenants/acme/${path}`, title] as const),
  ],
] as const) {
  test.describe(where, () => {
    test.use({ tunnel });

    for (const [path, title] of pages) {
      test(`${title} opens in light and dark and says what everything on it is`, async ({ page }) => {
        const grounds = [];
        for (const [colorScheme, width] of [["light", 1440], ["dark", 1024]] as const) {
          await page.setViewportSize({ width, height: 900 });
          await page.emulateMedia({ colorScheme });
          await page.goto(`/gatekeeper/${path}`);
          await opened(page, title);
          await expect(page).toHaveTitle(`${title} · GateKeeper`);
          await expect(page.getByRole("alert")).toHaveCount(0);
          const current = page.getByRole("navigation", { name: "Pages" }).locator("[aria-current]");
          await expect(current).toHaveText(title);
          await expect(page.getByRole("main")).toHaveCount(1);
          await expectNames(page.locator("body"));
          grounds.push(await page.evaluate(() => getComputedStyle(document.body).backgroundColor));
        }
        expect(grounds[0]).not.toBe(grounds[1]);
      });
    }
  });
}

test("the policy editor says what everything on it is", async ({ page }) => {
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await page.goto("/gatekeeper/admin/policies");
    await page.getByRole("link", { name: "Product development" }).click();
    await opened(page, "Product development");
    const canvas = page.getByRole("application", { name: "Policy canvas" });
    await canvas.getByRole("group", { name: "Engineering Group · 8 members", exact: true }).click();
    await expect(page.getByRole("complementary", { name: "Settings of Engineering" })).toBeVisible();
    await expectNames(page.locator("body"));
  }
});

test("a small laptop shows the last column of the widest tables", async ({ page, request }) => {
  const timezone = "America/Argentina/Buenos_Aires";
  const policy = { name: "Night shift", timezone, enabled: false, sort: 8, blocks: [], edges: [] };
  await api(request, "POST", "policies", policy);
  const group = "Platform engineering and site reliability, Berlin office";
  const { id } = await api<{ id: number }>(request, "POST", "groups", { name: group, user_ids: [] });
  await api(request, "POST", "users", {
    username: "maximiliane.von.hohenstein-berg1",
    display_name: "Maximiliane Friederike von Hohenstein-Bergmann",
    group_ids: [id],
    ends_at: null,
  });
  const tomorrow = Date.now() + 86_400_000;
  await api(request, "POST", "seat-invites", {
    ...{ seats: 1000, group_ids: [id] },
    ...{ expires_at: tomorrow, access_ends_at: tomorrow + 86_400_000 },
  });
  // 1024 px without the scroll bar, which this browser hides.
  await page.setViewportSize({ width: 1009, height: 900 });
  for (const [path, button] of [
    ["prices", "Save"],
    ["policies", "Delete Night shift"],
    ["providers", "Delete endpoint anthropic"],
    ["users", "Keys and invites of maximiliane.von.hohenstein-berg1"],
    // The table of the seat codes is on the same page and drawn once its own answer is there.
    ["users", /^Close the seat code of /],
    ["groups", `Delete ${group}`],
    ["access-review", "Keys and models of maximiliane.von.hohenstein-berg1"],
  ] as [string, string | RegExp][]) {
    await page.goto(`/gatekeeper/admin/${path}`);
    await expect(page.getByRole("button", { name: button, exact: true })).toBeVisible();
    const tooWide = await page
      .getByRole("table")
      .evaluateAll((tables) =>
        tables.filter((table) => table.scrollWidth > table.parentElement!.clientWidth).length,
      );
    expect(tooWide, path).toBe(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth), path).toBe(1009);
  }
});

test("while the code of a page loads, the page before stays and the navigation works", async ({
  page,
}) => {
  await page.goto("/gatekeeper/admin/settings");
  await opened(page, "Settings");
  const main = page.getByRole("main");
  await expect(main).toHaveAttribute("aria-busy", "false");
  await page.route(/\/assets\/Usage-/, () => {}); // never answered
  const days = page.getByRole("spinbutton", { name: "Audit log, days" });
  const before = await days.inputValue();
  await days.focus();
  // Without the mouse, which would move the focus by itself.
  await page.getByRole("link", { name: "Usage", exact: true }).dispatchEvent("click");
  await expect(main).toHaveAttribute("aria-busy", "true");
  await page.keyboard.type("1");
  await expect(days).toHaveValue(before);
  await expect(main.getByRole("status").first()).toHaveText("Loading");
  await expect(main.locator("> [inert]")).toHaveCSS("opacity", "0.45");
  await expect(page.locator("h1")).toHaveText("Settings");
  await page.getByRole("link", { name: "Groups" }).click();
  await opened(page, "Groups");
  await expect(main).toHaveAttribute("aria-busy", "false");

  // The first page has none before it.
  await page.goto("/gatekeeper/admin/usage", { waitUntil: "commit" });
  await expect(page.getByText("maya.lindqvist")).toBeVisible(); // only the code is missing now
  await expect(main.getByRole("status")).toHaveText("Loading");
  expect((await main.getByRole("status").boundingBox())!.height).toBeGreaterThan(50);
});

test.describe("when the code of a page is gone", () => {
  test.use({ expectedErrors: /status of 404|dynamically imported module/ });

  test("the page says why and reloads", async ({ page }) => {
    await page.goto("/gatekeeper/admin/settings");
    await opened(page, "Settings");
    await page.route(/\/assets\/Groups-/, (route) => route.fulfill({ status: 404 }));
    await page.getByRole("link", { name: "Groups" }).click();
    await opened(page, "This page could not be loaded");
    await expect(page.getByRole("main")).toContainText("GateKeeper was probably updated");
    await page.unroute(/\/assets\/Groups-/);
    await page.getByRole("button", { name: "Reload" }).click();
    await opened(page, "Groups");
  });
});

// `through`: a button of the first dialog that hands over to the one under test.
for (const [path, opener, title, through] of [
  ["users", "Invite people", "Invite people"],
  ["users", "Invite people", "New user", "One person"],
  ["users", "Invite people", "Several people (seats)", "Several people (seats)"],
  ["users", "Keys and invites of lars.jensen", "Lars Jensen"],
  ["groups", "Edit Research", "Edit group"],
  ["groups", "Delete Marketing", "Delete group"],
  ["providers", "New provider", "New provider"],
  ["providers", "Edit gpu-02", "Edit gpu-02"],
  ["providers", "Publish gpt-5-nano", "Publish model"],
  ["policies", "New policy", "New policy"],
] as const) {
  test(`the dialog "${title}" of "${opener}" takes the focus and gives it back`, async ({ page }) => {
    await page.goto(`/gatekeeper/admin/${path}`);
    const button = page.getByRole("button", { name: opener, exact: true });
    await button.press("Enter");
    if (through) await page.getByRole("button", { name: through, exact: true }).press("Enter");
    const dialog = page.getByRole(/^Delete/.test(opener) ? "alertdialog" : "dialog", { name: title });
    await expect(dialog.locator(":focus")).toHaveCount(1);
    await expectNames(dialog);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
    await expect(button).toBeFocused();
  });
}

test.describe("a deletion", () => {
  // A name that no other test uses: all of them share one server.
  const PROVIDER = "Retired";

  test.afterEach(async ({ request }) => {
    for (const { id, name } of await api<Provider[]>(request, "GET", "providers")) {
      if (name === PROVIDER) await api(request, "DELETE", `providers/${id}`);
    }
  });

  test("leaves the focus on the page and the page where it was", async ({ page, request }) => {
    const { id: provider_id } = await api<Provider>(request, "POST", "providers", {
      ...{ name: PROVIDER, per_user_token: false, tokens_on_new_host: null },
    });
    const { id: endpoint_id } = await api<{ id: number }>(request, "POST", "endpoints", {
      ...{ provider_id, name: "retired-01", kind: "custom", base_url: "http://127.0.0.1:1" },
      ...{ auth_style: "none", apis: ["chat"], priority: 0, weight: 1, max_running: null, enabled: false },
    });
    for (const name of ["retired-a", "retired-b"]) {
      await api(request, "POST", "models", {
        ...{ provider_id, public_name: name, display_name: name, description: "", published: false },
        endpoints: [{ endpoint_id, upstream_name: name }],
      });
    }
    // Without the cards of other providers, which other specs add, change and remove meanwhile.
    await page.route("**/api/admin/providers", async (route) => {
      const response = await route.fetch();
      const providers: Provider[] = await response.json();
      await route.fulfill({ response, json: providers.filter(({ id }) => id === provider_id) });
    });
    await page.goto("/gatekeeper/admin/providers");
    await opened(page, "Providers");

    /** Deletes by keyboard what has the button `Delete ${kind} ${name}`. */
    const remove = async (kind: string, name: string) => {
      const button = page.getByRole("button", { name: `Delete ${kind} ${name}` });
      await button.press("Enter");
      const question = page.getByRole("alertdialog", { name: `Delete ${kind}` });
      await question.getByRole("button", { name: `Delete ${kind}` }).press("Enter");
      await expect(button).toHaveCount(0);
      await expect(page.getByRole("main")).toBeFocused();
      await expect(page.getByRole("main")).toHaveCSS("outline-style", "none");
    };
    /** Tab goes on from the text that was clicked, not from the top of the page. */
    const clickAndTab = async () => {
      await page.getByText("retired-b", { exact: true }).first().click();
      await page.keyboard.press("Tab");
      await expect(page.getByRole("button", { name: "Publish retired-b" })).toBeFocused();
    };
    await clickAndTab();

    // Narrow, the navigation is above the page, and bringing `<main>` into view would scroll past it.
    // So a window that ends at a row of the card, with the page scrolled by only a little.
    await page.setViewportSize({ width: 700, height: 900 });
    const height = await page
      .getByRole("button", { name: "Delete model retired-a" })
      .evaluate((button) => Math.ceil(button.getBoundingClientRect().bottom + scrollY) - 40);
    await page.setViewportSize({ width: 700, height });
    await page.evaluate(() => scrollTo(0, 40));
    const heading = page.getByRole("heading", { name: PROVIDER, exact: true });
    const before = (await heading.boundingBox())!.y;
    await remove("model", "retired-a");
    expect(await page.evaluate(() => scrollY)).toBe(40);
    expect((await heading.boundingBox())!.y).toBe(before);
    await clickAndTab();

    await remove("endpoint", "retired-01");
    await remove("provider", PROVIDER);
  });
});

test.describe("with the everyday key", () => {
  test.use({ tunnel: "EVERYDAY", expectedErrors: /status of 403/ });

  test("the address alone leads to the app, and an admin page to an explanation", async ({ page }) => {
    await page.goto("/");
    await opened(page, "Overview");
    await expect(page).toHaveURL(/\/gatekeeper\/$/);
    await expect(page.getByRole("link", { name: "Security" })).toHaveCount(0);

    const answer = await page.goto("/gatekeeper/admin/users");
    expect(answer?.status()).toBe(403);
    await expect(page.getByRole("heading")).toHaveText("This page needs an admin key");
    await page.getByRole("link", { name: "Back to your account" }).click();
    await opened(page, "Overview");
  });
});
