import type { AssignedProvider, Model } from "@gatekeeper/shared/api";

import {
  addModel,
  apiAt,
  expect,
  grant,
  modelServer,
  modelsOf,
  opened,
  remove,
  test,
} from "../fixtures";

test.use({ tunnel: "SERVICE" });
// One after the other: the clean-up after each test removes what the other one uses.
test.describe.configure({ mode: "default" });

// Names that no other test uses: all of them share one server.
const GLOBAL = "spare";
const OWN = "lakeside-own";
const PRICES = { price_in: 1_000_000, price_cache_read: 0, price_cache_write: 0, price_out: 0 };

const service = apiAt("service/");
const lakeside = apiAt("service/tenants/lakeside/admin/");
const acme = apiAt("service/tenants/acme/admin/");

test.afterEach(async ({ request }) => {
  await remove(acme, request, "policies", GLOBAL);
  await remove(service, request, "providers", GLOBAL);
  await remove(lakeside, request, "providers", OWN);
});

test("a provider of the service is assigned, used in a policy and withdrawn", async ({
  page,
  request,
  everyday,
}) => {
  const server = await modelServer(acme, request);
  const { public_name } = await addModel(service, request, GLOBAL, server, PRICES);

  await page.goto("/gatekeeper/service/tenants");
  await page.getByRole("link", { name: "Acme" }).click();
  await opened(page, "Acme");
  await page.getByRole("button", { name: "Assign provider" }).click();
  const dialog = page.getByRole("dialog", { name: "Assign provider" });
  await expect(dialog.getByRole("combobox", { name: "Provider" })).toHaveText(GLOBAL);
  await dialog.getByRole("button", { name: "Assign", exact: true }).click();
  await expect(dialog).toHaveCount(0);

  // The assignment alone gives nobody access.
  expect(await modelsOf(everyday)).not.toContain(public_name);
  const assigned = await acme<AssignedProvider[]>(request, "GET", "assigned-providers");
  await grant(acme, request, everyday, GLOBAL, assigned.find(({ name }) => name === GLOBAL)!.id);
  expect(await modelsOf(everyday)).toContain(public_name);
  const data = { model: public_name, messages: [{ role: "user", content: "Hello" }] };
  const answer = await everyday.post("/v1/chat/completions", { data });
  expect(answer.status(), await answer.text()).toBe(200);

  await page.getByRole("button", { name: `Withdraw ${GLOBAL}` }).click();
  const question = page.getByRole("alertdialog", { name: `Withdraw ${GLOBAL}` });
  await question.getByRole("button", { name: "Withdraw" }).click();
  await expect(question).toHaveCount(0);
  expect(await modelsOf(everyday)).not.toContain(public_name);
  const refused = await everyday.post("/v1/chat/completions", { data });
  expect(refused.status(), await refused.text()).toBe(404);

  await page.getByRole("link", { name: "Open", exact: true }).click();
  await opened(page, "Security");
  await expect(page.getByText("You are in Acme as service admin.")).toBeVisible();
  await page.getByRole("link", { name: "Providers" }).click();
  const card = page.getByRole("region", { name: `${GLOBAL}, provided by your service` });
  await expect(card).toContainText("No longer assigned");
});

test("a price typed in one organization is not in another", async ({ page, request }) => {
  const server = await modelServer(acme, request);
  const typed = await addModel(lakeside, request, OWN, server, PRICES);
  // Ids start again in every organization, so a form that stayed would show the price at this one.
  const models = await acme<Model[]>(request, "GET", "models");
  const { public_name } = models.find(({ id, published }) => id === typed.id && published)!;

  await page.goto("/gatekeeper/service/tenants/acme/admin/prices");
  const other = page.getByRole("textbox", { name: `Input price of ${public_name}` });
  const before = await other.inputValue();
  await page.getByRole("link", { name: "Back to tenants" }).click();
  await page.getByRole("link", { name: "Lakeside School" }).click();
  await page.getByRole("link", { name: "Open", exact: true }).click();
  await page.getByRole("link", { name: "Prices" }).click();
  await page.getByRole("textbox", { name: `Input price of ${typed.public_name}` }).fill("77");
  await expect(page.getByRole("button", { name: "Save 1 changed" })).toBeVisible();

  // Straight from the one page to the other.
  await page.evaluate(() => history.go(-4));
  await expect(page.getByText("You are in Acme as service admin.")).toBeVisible();
  await expect(other).toHaveValue(before);
  await expect(page.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
});
