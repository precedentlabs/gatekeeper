import { execFile } from "node:child_process";
import { promisify } from "node:util";

import { expect, opened, test } from "../fixtures";

test("a new price counts for the next request", async ({ page, everyday }) => {
  await page.goto("/gatekeeper/admin/prices");
  for (const [kind, price] of [["Input", "2"], ["Cache read", "1"], ["Output", "10"]] as const) {
    await page.getByRole("textbox", { name: `${kind} price of gpt-oss-120b` }).fill(price);
  }
  await page.getByRole("button", { name: "Save 1 changed" }).click();
  await expect(page.getByText("Prices saved")).toBeVisible();
  await expect(page.getByRole("row", { name: "gpt-oss-120b" })).not.toContainText("unpriced");

  const data = { model: "gpt-oss-120b", messages: [{ role: "user", content: "Hello" }] };
  const answer = await everyday.post("/v1/chat/completions", { data });
  expect(answer.status(), await answer.text()).toBe(200);

  // 400 new and 800 cached tokens in, 60 out. Everything before had no price.
  await expect(async () => {
    await page.goto("/gatekeeper/admin/dashboard");
    await opened(page, "Dashboard");
    const row = page.getByRole("row", { name: /^gpt-oss-120b / });
    await expect(row).toContainText("$0.0022", { timeout: 1000 });
  }).toPass();
});

test("a new user joins with the invite", async ({ page }, testInfo) => {
  await page.goto("/gatekeeper/admin/users");
  await page.getByRole("button", { name: "Invite people" }).click();
  await page.getByRole("button", { name: "One person" }).click();
  await page.getByRole("textbox", { name: "Username" }).fill("ida.berg");
  await page.getByRole("textbox", { name: "Display name" }).fill("Ida Berg");
  await page.getByRole("checkbox", { name: "Research" }).check();
  await page.getByRole("button", { name: "Create user and invite" }).click();
  const dialog = page.getByRole("dialog", { name: "Invite for ida.berg" });
  const invite = await dialog.getByText(/^gk2_/).innerText();

  const run = promisify(execFile);
  const metadata = await run("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
    maxBuffer: 1 << 24,
  });
  const gatekeeper = `${JSON.parse(metadata.stdout).target_directory}/debug/gatekeeper`;
  const join = run(gatekeeper, ["join", invite, "--dir", testInfo.outputPath("client")]);
  join.child.stdin!.end("\n"); // no passphrase
  expect((await join).stdout).toContain("Joined as acme/ida.berg.");

  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(page.getByRole("row", { name: "Ida Berg" })).toContainText("Research");
  await page.getByRole("button", { name: "Keys and invites of ida.berg" }).click();
  const user = page.getByRole("dialog", { name: "Ida Berg" });
  await expect(user.getByRole("listitem")).toContainText("SHA512:");
  await user.getByRole("button", { name: "Close" }).click();
  await page.getByRole("link", { name: "Security" }).click();
  await expect(page.getByRole("cell", { name: "An invite for “ida.berg” was used" })).toBeVisible();
});

test("a shorter retention is confirmed and kept", async ({ page }) => {
  await page.goto("/gatekeeper/admin/settings");
  const period = page.getByRole("spinbutton", { name: "Audit log, days" });
  await period.fill("30");
  const card = page.locator("section", { has: period });
  await card.getByRole("button", { name: "Save" }).click();
  const question = page.getByRole("alertdialog", { name: "Shorten retention?" });
  await expect(question).toContainText(/The next purge removes [1-9][\d,]* audit entries/);
  await question.getByRole("button", { name: "Shorten retention" }).click();
  await expect(page.getByText("Retention saved")).toBeVisible();
  await page.reload();
  await expect(period).toHaveValue("30");
  await page.getByRole("link", { name: "Security" }).click();
  await expect(page.getByRole("cell", { name: "audit_retention_days 365 → 30" })).toBeVisible();
});
