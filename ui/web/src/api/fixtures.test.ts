import type { Group, Me, Model, ProviderToken, SeatInvite, User } from "@gatekeeper/shared/api";
import { expect, test, vi } from "vitest";

import { respond } from "./fixtures";

const send = async <T>(method: string, path: string, body?: unknown): Promise<T> => {
  const response = respond(path, { method, body: JSON.stringify(body) });
  return (response.status === 204 ? undefined : await response.json()) as T;
};

test("prices and `unpriced` follow the models", async () => {
  const input = { public_name: "m", display_name: "", description: "", published: false };
  const endpoints = [{ endpoint_id: 1, upstream_name: "gpt-5" }];

  const edited = await send<Model>("PUT", "admin/models/1", { ...input, endpoints });
  expect(edited).toMatchObject({ public_name: "m", price_in: 1_250_000, unpriced: false });

  const created = await send<Model>("POST", "admin/models", { ...input, provider_id: 1, endpoints });
  expect(created).toMatchObject({ price_in: null, unpriced: true });

  const prices = { price_in: 1, price_cache_read: null, price_cache_write: null, price_out: 0 };
  const saved = await send<Model[]>("PUT", "admin/prices", [{ model_id: created.id, ...prices }]);
  expect(saved.find((m) => m.id === created.id)).toMatchObject({ ...prices, unpriced: false });
});

test("membership is the same seen from users and from groups", async () => {
  const groupIds = async (id: number) =>
    (await send<User[]>("GET", "admin/users")).find((user) => user.id === id)?.group_ids;
  const members = async (id: number) =>
    (await send<Group[]>("GET", "admin/groups")).find((group) => group.id === id)?.user_ids;

  await send("PUT", "admin/groups/1", {
    name: "engineering",
    add_user_ids: [3],
    remove_user_ids: [1, 2],
  });
  expect(await groupIds(3)).toEqual([1]);
  expect(await groupIds(1)).toEqual([]);

  await send("PUT", "admin/users/3", { display_name: "Carol", enabled: true, group_ids: [2, 3] });
  expect([await members(1), await members(2), await members(3)]).toEqual([[], [2, 3], [3]]);

  await send("DELETE", "admin/users/3");
  expect(await members(3)).toEqual([]);
});

test("a token is kept until it is removed", async () => {
  const tokens = () => send<ProviderToken[]>("GET", "me/tokens");
  const missing = { provider_id: 1, provider: "openai", has_access: true, set_at: null };
  expect(await tokens()).toEqual([missing]);

  const set = await send<ProviderToken>("PUT", "me/tokens/1", { token: "sk-1" });
  expect(set).toEqual({ ...missing, set_at: expect.any(Number) as number });
  expect(await tokens()).toEqual([set]);
  expect(await send("POST", "me/tokens/1/check")).toEqual({ outcome: "accepted" });

  await send("DELETE", "admin/users/1/tokens/1");
  expect(await tokens()).toEqual([missing]);
});

test("the service's users are in no group", async () => {
  const users = await send<User[]>("GET", "service/users");
  expect(users).not.toEqual([]);
  expect(users.flatMap((user) => user.group_ids)).toEqual([]);
});

test("a closed seat code is closed in the list", async () => {
  const codes = () => send<SeatInvite[]>("GET", "admin/seat-invites");
  const open = (await codes()).find((code) => code.closed_at === null)!;

  await send("POST", `admin/seat-invites/${open.id}/close`);
  expect((await codes()).find((code) => code.id === open.id)?.closed_at).toEqual(expect.any(Number));
});

test.each([
  ["/gatekeeper/", "", "admin"],
  ["/gatekeeper/", "?role=service", "service"],
  ["/gatekeeper/service/settings", "", "service"],
])("`me` of %s%s has the role %s", async (pathname, search, role) => {
  vi.stubGlobal("location", { pathname, search });
  expect((await send<Me>("GET", "me")).role).toBe(role);
  vi.unstubAllGlobals();
});
