import type { Me, Policy, Provider } from "@gatekeeper/shared/api";

import { api, expect, modelsOf, opened, test, UNLIMITED } from "../fixtures";

// Names that no other test uses: all of them share one server.
const PROVIDER = "LiteLLM";
const POLICY = "LiteLLM trial";
const MODELS = ["team-small", "team-large"];
/** The one token that the model server of the demo takes in its folder `litellm`. */
const TOKEN = "sk-demo-user";

// The new endpoint is asked for its models, which the server refuses without a key.
test.use({ expectedErrors: /status of 400/ });

test.afterEach(async ({ request }) => {
  for (const { id, name } of await api<Policy[]>(request, "GET", "policies")) {
    if (name === POLICY) await api(request, "DELETE", `policies/${id}`);
  }
  for (const { id, name } of await api<Provider[]>(request, "GET", "providers")) {
    if (name === PROVIDER) await api(request, "DELETE", `providers/${id}`);
  }
});

test("a provider that requires user tokens serves a user with their own", async ({
  page,
  request,
  everyday,
}) => {
  const listed = async () =>
    (await modelsOf(everyday)).filter((id) => MODELS.includes(id));
  const data = { model: "team-small", messages: [{ role: "user", content: "Hello" }] };

  const before = await api<Provider[]>(request, "GET", "providers");
  const gpu = before.flatMap((p) => p.endpoints).find((e) => e.name === "gpu-01")!;
  const server = new URL(gpu.base_url);

  await page.goto("/gatekeeper/admin/providers");
  await page.getByRole("button", { name: "New provider" }).click();
  const creating = page.getByRole("dialog", { name: "New provider" });
  await creating.getByRole("textbox", { name: "Name" }).fill(PROVIDER);
  await creating.getByRole("switch", { name: "Per-user token required" }).check();
  const onNewHost = creating.getByRole("combobox", { name: "When an endpoint moves to a new host" });
  await expect(onNewHost).toHaveText("Delete all user tokens");
  await creating.getByRole("button", { name: "Create and add an endpoint" }).click();
  const adding = page.getByRole("dialog", { name: `New endpoint of ${PROVIDER}` });
  await adding.getByRole("textbox", { name: "Base URL" }).fill(`${server.origin}/litellm/v1`);
  await adding.getByRole("button", { name: "Add and discover models" }).click();
  await expect(
    page.getByText(`${PROVIDER}: The endpoint refused to list its models.`),
  ).toBeVisible();

  const after = await api<Provider[]>(request, "GET", "providers");
  const { id: provider_id, endpoints } = after.find((p) => p.name === PROVIDER)!;
  for (const name of MODELS) {
    await api(request, "POST", "models", {
      ...{ provider_id, public_name: name, display_name: name, description: "", published: true },
      endpoints: [{ endpoint_id: endpoints[0]!.id, upstream_name: name }],
    });
  }
  const me: Me = await (await everyday.get("/gatekeeper/api/me")).json();
  const [user, provider] = ["1", "2"].map((n) => `6f1f7a52-5d0f-4f0e-9a51-3f1f5f3d000${n}`);
  await api(request, "POST", "policies", {
    ...{ name: POLICY, timezone: "UTC", enabled: true, sort: 10 },
    blocks: [
      { id: user, kind: "user", user_id: me.user_id, settings: UNLIMITED, x: 0, y: 0 },
      { id: provider, kind: "provider", provider_id, settings: UNLIMITED, x: 320, y: 0 },
    ],
    edges: [{ from: user, to: provider }],
  });

  await page.reload();
  const card = page.getByRole("region", { name: PROVIDER, exact: true });
  const missing = card.getByRole("button", { name: `1 without a token for ${PROVIDER}` });
  await missing.click();
  const without = page.getByRole("dialog", { name: `Without a token for ${PROVIDER}` });
  await expect(without.getByRole("listitem")).toHaveText([me.username]);

  expect(await listed()).toEqual([]);
  const refused = await everyday.post("/v1/chat/completions", { data });
  expect(refused.status(), await refused.text()).toBe(403);
  expect((await refused.json()).error.code).toBe("user_token_required");

  await page.goto(`${process.env.EVERYDAY_URL}/gatekeeper/models`);
  await opened(page, "Models");
  const field = page.getByLabel(`Token for ${PROVIDER}`, { exact: true });
  const save = page.getByRole("button", { name: `Save the token for ${PROVIDER}` });
  await field.fill("sk-wrong");
  await save.click();
  await expect(page.getByText(`${PROVIDER} refuses the token`)).toBeVisible();
  expect(await listed()).toEqual(["team-large", "team-small"]);
  await page.getByRole("button", { name: `Replace the token for ${PROVIDER}` }).click();
  await field.fill(TOKEN);
  await save.click();
  await expect(page.getByText(`${PROVIDER} accepts the token`)).toBeVisible();
  await expect(field).toHaveCount(0);
  await expect(page.locator("body")).not.toContainText(TOKEN);

  expect(await listed()).toEqual(["team-small"]);
  const answer = await everyday.post("/v1/chat/completions", { data });
  expect(answer.status(), await answer.text()).toBe(200);

  await page.goto("/gatekeeper/admin/providers");
  await opened(page, "Providers");
  await expect(missing).toHaveCount(0);
  await card.getByRole("button", { name: `Edit ${PROVIDER}`, exact: true }).click();
  const editing = page.getByRole("dialog", { name: `Edit ${PROVIDER}` });
  // The same server under another name is another host.
  const moved = `http://localhost:${server.port}/litellm/v1`;
  await editing.getByRole("textbox", { name: "Base URL" }).fill(moved);
  await expect(editing.getByRole("alert")).toHaveText(
    `This is a new host. All stored user tokens of ${PROVIDER}, if any, are deleted when you save.`,
  );
  await editing.getByRole("button", { name: "Save" }).click();
  await expect(missing).toBeVisible();
  expect(await listed()).toEqual([]);
});
