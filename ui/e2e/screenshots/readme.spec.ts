import { writeFile } from "node:fs/promises";

import { type Locator, type Page, test } from "@playwright/test";

import { opened } from "../fixtures";

const ASSETS = new URL("../../../docs/assets/", import.meta.url);
const EVERYDAY = "http://127.0.0.1:8080/gatekeeper/";
const ADMIN = "http://127.0.0.1:8081/gatekeeper/";
const SERVICE = "http://127.0.0.1:8082/gatekeeper/";

type Box = { x: number; y: number; width: number; height: number };

async function boxOf(part: Locator) {
  const box = await part.boundingBox();
  if (!box) throw new Error(`not shown: ${part}`);
  return box;
}

/** The page's content without the navigation, down to the lower edge of `last`. */
async function upTo(page: Page, last: Locator, margin = 20): Promise<Box> {
  const main = await boxOf(page.getByRole("main"));
  const end = await boxOf(last);
  return { x: main.x + 16, y: 0, width: main.width - 32, height: end.y + end.height + margin };
}

/** The smallest box around all of `parts`, with room around it. */
async function around(parts: Locator, margin = 16): Promise<Box> {
  const boxes = await Promise.all((await parts.all()).map(boxOf));
  const x = Math.min(...boxes.map((box) => box.x)) - margin;
  const y = Math.min(...boxes.map((box) => box.y)) - margin;
  const width = Math.max(...boxes.map((box) => box.x + box.width)) + margin - x;
  const height = Math.max(...boxes.map((box) => box.y + box.height)) + margin - y;
  return { x, y, width, height };
}

async function shoot(page: Page, name: string, clip: Box) {
  const png = await page.screenshot({ clip, animations: "disabled" });
  // Playwright writes PNG and JPEG only; Chromium itself encodes WebP, in a page without a policy
  // that forbids the data URL.
  const blank = await page.context().newPage();
  const webp = await blank.evaluate(async (data) => {
    const image = new Image();
    image.src = `data:image/png;base64,${data}`;
    await image.decode();
    const canvas = document.createElement("canvas");
    [canvas.width, canvas.height] = [image.width, image.height];
    canvas.getContext("2d")?.drawImage(image, 0, 0);
    return canvas.toDataURL("image/webp", 0.9).split(",")[1];
  }, png.toString("base64"));
  await blank.close();
  const file = new URL(`${name}-${test.info().project.name}.webp`, ASSETS);
  await writeFile(file, Buffer.from(webp ?? "", "base64"));
}

// The graph alone, at its full size: the README shows it narrower than a window, and a block's text
// must still be readable there.
test("policy editor", async ({ page }) => {
  // Large enough that the whole graph fits without being scaled down.
  await page.setViewportSize({ width: 1700, height: 1200 });
  await page.goto(`${ADMIN}admin/policies`);
  await page.getByRole("link", { name: "Product development" }).click();
  await opened(page, "Product development");
  const canvas = page.getByRole("application", { name: "Policy canvas" });
  await canvas.locator(".react-flow__edge").last().waitFor({ state: "attached" });
  await page.getByRole("button", { name: "Fit View" }).click();
  await shoot(page, "policy-editor", await around(canvas.locator(".react-flow__node")));
});

test("access review", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1400 });
  await page.goto(`${ADMIN}admin/access-review`);
  await opened(page, "Access review");
  await page.getByLabel("Search users, groups, keys, models, policies").fill("david.cohen");
  const user = page.getByRole("row").filter({ hasText: "David Cohen" });
  await user.getByRole("button").click();
  await shoot(page, "access-review", await upTo(page, user.locator("+ tr")));
});

test("dashboard", async ({ page }) => {
  await page.goto(`${ADMIN}admin/dashboard`);
  await opened(page, "Dashboard");
  await shoot(page, "dashboard", await upTo(page, page.getByRole("row").nth(8), 0));
});

test("connect", async ({ page }) => {
  await page.goto(`${EVERYDAY}connect`);
  await opened(page, "Connect");
  // The Codex settings are the first block of code on the page.
  await shoot(page, "connect", await upTo(page, page.locator("pre").first(), 30));
});

test("tenant", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1400 });
  await page.goto(`${SERVICE}service/tenants/lakeside`);
  await opened(page, "Lakeside School");
  const providers = page.locator("section", {
    has: page.getByRole("heading", { name: "Providers of the service" }),
  });
  await providers.getByRole("heading", { name: "GPU cloud" }).waitFor();
  await shoot(page, "tenant", await upTo(page, providers));
});

test("invoices", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1600 });
  await page.goto(`${SERVICE}service/invoices`);
  await opened(page, "Invoices");
  const lakeside = page.locator("section", {
    has: page.getByRole("heading", { name: "Lakeside School" }),
  });
  await lakeside.waitFor();
  await shoot(page, "invoices", await upTo(page, lakeside));
});
