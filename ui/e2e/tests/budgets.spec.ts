import { addModel, api, expect, grant, modelServer, opened, remove, test } from "../fixtures";

// A name that no other test uses: all of them share one server.
const NAME = "metered";

test.afterEach(async ({ request }) => {
  await remove(api, request, "policies", NAME);
  await remove(api, request, "providers", NAME);
});

test("a used-up budget refuses requests and is named above every page", async ({
  page,
  request,
  everyday,
}) => {
  const prices = { price_in: 0, price_cache_read: 0, price_cache_write: 0, price_out: 10_000_000 };
  const server = await modelServer(api, request);
  const { provider_id, public_name } = await addModel(api, request, NAME, server, prices);
  // Each answer has 60 output tokens, so it costs $0.0006.
  await grant(api, request, everyday, NAME, provider_id, 1000);
  const ask = () =>
    everyday.post("/v1/chat/completions", {
      data: { model: public_name, messages: [{ role: "user", content: "Hello" }] },
    });
  const overview = `${process.env.EVERYDAY_URL}/gatekeeper/`;
  const banner = page.getByRole("region", { name: "Monthly limits" });
  const used = (amount: string) =>
    expect(async () => {
      await page.goto(overview);
      await opened(page, "Overview");
      await expect(page.getByText(`${amount} of $0.001`, { exact: true })).toBeVisible({ timeout: 1000 });
    }).toPass();

  expect((await ask()).status()).toBe(200);
  await used("$0.0006");
  await expect(banner).toHaveCount(0);

  expect((await ask()).status()).toBe(200);
  await used("$0.0012");
  const refused = await ask();
  expect(refused.status(), await refused.text()).toBe(403);
  expect((await refused.json()).error.code).toBe("monthly_limit_reached");
  await page.getByRole("link", { name: "Models" }).click();
  await opened(page, "Models");
  await expect(banner).toContainText(`Your monthly budget of “${NAME}” is used up`);
});
