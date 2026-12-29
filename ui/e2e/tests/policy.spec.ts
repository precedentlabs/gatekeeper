import type { Policy } from "@gatekeeper/shared/api";
import type { Locator, Page } from "@playwright/test";

import { api, expect, modelsOf, opened, test, UNLIMITED } from "../fixtures";

const canvasOf = (page: Page) => page.getByRole("application", { name: "Policy canvas" });

/** The block whose title is `name`; links are named after both of their blocks. */
const blockOf = (page: Page, name: string) =>
  canvasOf(page).locator(".react-flow__node").filter({ has: page.getByTitle(name, { exact: true }) });

/** Draws a link with the mouse, from the right side of one block to the left side of another. */
async function drawLink(page: Page, from: Locator, to: Locator) {
  await from.locator(".react-flow__handle.source").hover();
  await page.mouse.down();
  await to.locator(".react-flow__handle.target").hover();
  await page.mouse.up();
}

/** Every block with its place, and how many links there are. */
async function drawing(page: Page) {
  const places = await canvasOf(page)
    .locator(".react-flow__node")
    .evaluateAll((nodes: HTMLElement[]) =>
      nodes.map((node) => `${node.innerText} ${node.style.transform}`).sort(),
    );
  return { places, links: await canvasOf(page).locator(".react-flow__edge").count() };
}

const settingsOf = (page: Page, name: string) =>
  page.getByRole("complementary", { name: `Settings of ${name}` });

async function setRpm(page: Page, name: string, rpm: string) {
  await blockOf(page, name).click();
  const settings = settingsOf(page, name);
  await settings.getByRole("combobox", { name: "Requests per minute" }).click();
  await page.getByRole("option", { name: "Value" }).click();
  await settings.getByRole("spinbutton", { name: "Requests per minute, value" }).fill(rpm);
}

async function save(page: Page) {
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Policy saved")).toBeVisible();
}

test("a policy drawn with the mouse is kept and in force", async ({ page, everyday }) => {
  expect(await modelsOf(everyday)).not.toContain("gpt-5");

  await page.goto("/gatekeeper/admin/policies");
  await page.getByRole("button", { name: "New policy" }).click();
  await page.getByRole("textbox", { name: "Name" }).fill("Trial of GPT-5");
  await page.getByRole("button", { name: "Create policy" }).click();
  await opened(page, "Trial of GPT-5");

  const drag = async (name: string, x: number, y: number) => {
    await page.getByRole("option", { name, exact: true }).dragTo(canvasOf(page), {
      targetPosition: { x, y },
    });
    // It lies where it was dropped, held by the middle of its header.
    const canvas = (await canvasOf(page).boundingBox())!;
    await expect(async () => {
      const block = (await blockOf(page, name).boundingBox())!;
      expect(Math.abs(block.x + block.width / 2 - canvas.x - x)).toBeLessThan(2);
      expect(Math.abs(block.y + 24 - canvas.y - y)).toBeLessThan(2);
    }).toPass({ timeout: 5000 });
  };
  await drag("Jonas Weber", 150, 60);
  await drag("OpenAI", 470, 100);
  await drag("gpt-5", 780, 140);
  const [jonas, openai, gpt] = ["Jonas Weber", "OpenAI", "gpt-5"].map((n) => blockOf(page, n));
  const links = canvasOf(page).locator(".react-flow__edge");
  await expect(links).toHaveCount(1); // the model, to its provider
  await expect(jonas!).toContainText("grants nothing");

  await drawLink(page, jonas!, gpt!);
  await expect(page.getByText("A link goes from a user or group to a provider")).toBeVisible();
  await expect(links).toHaveCount(1);
  await drawLink(page, jonas!, openai!);
  await expect(links).toHaveCount(2);
  await expect(canvasOf(page)).not.toContainText("grants nothing");

  await setRpm(page, "gpt-5", "10");
  await save(page);
  expect(await modelsOf(everyday)).toContain("gpt-5");
  await settingsOf(page, "gpt-5").getByRole("button", { name: "Close settings" }).click();
  const before = await drawing(page);
  await page.reload();
  await opened(page, "Trial of GPT-5");
  await expect(gpt!).toContainText(/Requests\/min\s*10/);
  expect(await drawing(page)).toEqual(before);

  const answer = await everyday.post("/v1/responses", { data: { model: "gpt-5", input: "Hello" } });
  expect(answer.status(), await answer.text()).toBe(200);
});

test("blocks that another admin adds to an open empty policy are in view", async ({ page, request }) => {
  const empty = { name: "Empty", timezone: "UTC", enabled: true, sort: 9, blocks: [], edges: [] };
  const policy = await api<Policy>(request, "POST", "policies", empty);
  await page.goto(`/gatekeeper/admin/policies/${policy.id}`);
  await opened(page, "Empty");
  // The editor fills the window, down to the margin below it.
  const editor = (await page.getByRole("region", { name: "Policy editor" }).boundingBox())!;
  const { height } = page.viewportSize()!;
  expect(editor.y + editor.height).toBeCloseTo(height - 24, 0);
  expect(await page.evaluate(() => document.documentElement.scrollHeight)).toBe(height);

  // Only the demo company's own providers: other specs add and remove providers meanwhile.
  const company = ["Anthropic", "On-premises", "OpenAI"];
  const listed = await api<{ id: number; name: string }[]>(request, "GET", "providers");
  const providers = listed.filter(({ name }) => company.includes(name));
  policy.blocks = providers.map(({ id }, i) => ({
    ...{ id: `6f1f7a52-5d0f-4f0e-9a51-3f1f5f3c000${i}`, kind: "provider", provider_id: id },
    ...{ settings: UNLIMITED, x: 320, y: i * 500 },
  }));
  await api(request, "PUT", `policies/${policy.id}`, policy);
  // As when the tab is opened again.
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange", { bubbles: true })));
  for (const { name } of providers) await expect(blockOf(page, name)).toBeInViewport({ ratio: 1 });
});

test.describe("when two admins edit the same policy", () => {
  test.use({ expectedErrors: /status of 409/ });

  test("the second save asks, and the log has the old and new values", async ({ page, request }) => {
    const { id: group_id } = await api<{ id: number }>(request, "POST", "groups", {
      name: "Interns",
      user_ids: [],
    });
    const [group, provider] = ["1", "2"].map((n) => `6f1f7a52-5d0f-4f0e-9a51-3f1f5f3a000${n}`);
    const settings = { ...UNLIMITED, rpm: 10 };
    const providers = await api<{ id: number; name: string }[]>(request, "GET", "providers");
    const provider_id = providers.find(({ name }) => name === "On-premises")!.id;
    const created = await api<Policy>(request, "POST", "policies", {
      ...{ name: "Interns", timezone: "UTC", enabled: true, sort: 9 },
      blocks: [
        { id: group, kind: "group", group_id, settings, x: 0, y: 0 },
        { id: provider, kind: "provider", provider_id, settings, x: 320, y: 0 },
      ],
      edges: [{ from: group, to: provider }],
    });
    const change = async (rpm: number) => {
      const policies = await api<Policy[]>(request, "GET", "policies");
      const current = policies.find(({ id }) => id === created.id)!;
      current.blocks.find(({ id }) => id === group)!.settings.rpm = rpm;
      await api(request, "PUT", `policies/${created.id}`, current);
    };

    await page.goto(`/gatekeeper/admin/policies/${created.id}`);
    const rpm = blockOf(page, "Interns").getByText("Requests/min").locator("..");
    await expect(rpm).toContainText("10");
    await change(11);
    await setRpm(page, "Interns", "20");
    await page.getByRole("button", { name: "Save" }).click();
    const question = page.getByRole("alertdialog", { name: "Someone else changed this policy" });
    await question.getByRole("button", { name: "Reload" }).click();
    await expect(rpm).toContainText("11");

    await change(12);
    await setRpm(page, "Interns", "20");
    await page.getByRole("button", { name: "Save" }).click();
    await question.getByRole("button", { name: "Overwrite" }).click();
    await expect(page.getByText("Policy saved")).toBeVisible();
    await expect(rpm).toContainText("20");

    await page.getByRole("link", { name: "Security" }).click();
    const text = "maya.lindqvist changed policy “Interns”: group “Interns” (Requests/min 12 → 20)";
    await expect(page.getByRole("cell", { name: text })).toBeVisible();
  });
});
