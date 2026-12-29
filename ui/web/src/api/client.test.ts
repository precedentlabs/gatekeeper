import { golden } from "@gatekeeper/shared/fixtures";
import { afterEach, expect, test, vi } from "vitest";

import { ApiError, api } from "./client";

function answer(respond: () => Response | Promise<Response>) {
  const fetch = vi.fn<(url: string, init: RequestInit) => Promise<Response>>(async () => respond());
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

afterEach(() => vi.unstubAllGlobals());

test.each([
  ["GET", () => api.get("admin/users"), null, undefined],
  ["POST", () => api.post("admin/users", { username: "dave" }), "1", '{"username":"dave"}'],
  ["POST", () => api.post("admin/endpoints/3/test"), "1", undefined],
  ["PUT", () => api.put("admin/users/2", { enabled: false }), "1", '{"enabled":false}'],
  ["DELETE", () => api.delete("admin/users/2"), "1", undefined],
])("%s sends the CSRF header unless it only reads", async (method, call, csrf, body) => {
  const fetch = answer(() => Response.json({}));
  await call();
  const [url, init] = fetch.mock.calls[0]!;
  expect(url).toMatch(/^\/gatekeeper\/api\/admin\//);
  expect(init.method).toBe(method);
  expect(new Headers(init.headers).get("x-gatekeeper-csrf")).toBe(csrf);
  expect(init.body).toBe(body);
});

test("a 2xx answer is its JSON, 204 is undefined", async () => {
  answer(() => Response.json(golden.me));
  expect(await api.get("me")).toEqual(golden.me);
  answer(() => new Response(null, { status: 204 }));
  expect(await api.delete("admin/users/3")).toBeUndefined();
});

test.each([
  [
    "API error body",
    () => Response.json(golden.error, { status: 400 }),
    {
      status: 400,
      message: golden.error.error.message,
      detail: { code: "invalid_policy", block_id: golden.error.error.block_id },
    },
  ],
  [
    "plain text from the tunnel client",
    () => new Response("tunnel is down", { status: 503 }),
    { status: 503, message: "GateKeeper answered with status 503.", detail: {} },
  ],
  [
    "a body cut off by a dropped tunnel",
    () =>
      new Response(new ReadableStream({ pull: (c) => c.error(new TypeError("network error")) })),
    { status: 0, message: "GateKeeper cannot be reached. Is the tunnel connected?", detail: {} },
  ],
  [
    "no answer",
    () => Promise.reject(new TypeError("Failed to fetch")),
    { status: 0, message: "GateKeeper cannot be reached. Is the tunnel connected?", detail: {} },
  ],
])("%s becomes an ApiError", async (_, respond, expected) => {
  answer(respond);
  const error = await api.put("admin/policies/x", {}).catch((e: unknown) => e);
  expect(error).toBeInstanceOf(ApiError);
  expect(error).toMatchObject(expected);
});
