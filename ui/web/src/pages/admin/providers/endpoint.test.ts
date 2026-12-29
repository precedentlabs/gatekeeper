import type { Api, AuthStyle, Kind } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { expect, test } from "vitest";

import {
  changesOrigin,
  formOf,
  isNewHost,
  newForm,
  toUpdate,
  withKey,
  withKind,
} from "./endpoint";

const all: Api[] = ["chat", "completions", "responses", "messages", "embeddings", "rerank"];

test.each<[Kind, string, AuthStyle, AuthStyle, Api[]]>([
  ["openai", "https://api.openai.com/v1", "bearer", "bearer", ["chat", "completions", "responses", "embeddings"]],
  ["anthropic", "https://api.anthropic.com/v1", "x-api-key", "x-api-key", ["messages"]],
  ["vllm", "", "none", "bearer", all],
  ["sglang", "", "none", "bearer", all],
  ["llamacpp", "", "none", "bearer", all],
  ["custom", "", "none", "none", []],
])("%s: defaults without and with a key", (kind, base_url, auth, keyed, apis) => {
  // Reached from another kind, as in the dialog, and opened directly.
  for (const form of [newForm(kind, "e"), withKind(newForm("openai", "e"), kind, false)]) {
    expect(toUpdate(form), kind).toStrictEqual({
      name: "e",
      kind,
      base_url,
      auth_style: auth,
      apis,
      priority: 0,
      weight: 1,
      max_running: null,
      enabled: true,
    });
    expect(withKey(form, { api_key: "sk" }, false).auth_style, kind).toBe(keyed);
  }
});

test.each<[string, boolean]>([
  ["https://api.example.com/v2", false],
  ["https://API.example.com:443/v1", false],
  ["http://api.example.com/v1", true],
  ["https://other.example.com/v1", true],
  ["https://api.example.com:8443/v1", true],
  ["https://", false],
  ["api.exam", false],
  ["", false],
])("%j is at another origin than the saved address: %s", (typed, expected) => {
  expect(changesOrigin("https://api.example.com/v1", typed)).toBe(expected);
});

// The endpoints of `local` are at 10.0.0.11:8000 and 10.0.0.12:8080.
test.each<[string, boolean]>([
  ["http://10.0.0.11:8000/v2", false],
  ["http://10.0.0.12:8080/v1", false],
  ["http://10.0.0.11:8080/v1", true],
  ["https://10.0.0.11:8000/v1", true],
  ["http://10.0.0.13:8000/v1", true],
  ["http://", false],
  ["", false],
])("%j is a new host of the provider: %s", (typed, expected) => {
  expect(isNewHost(golden.providers[2]!, typed)).toBe(expected);
});

test("every host is new to a provider without endpoints, but not an incomplete address", () => {
  const emptied = { ...golden.providers[2]!, endpoints: [] };
  expect(isNewHost(emptied, "http://10.0.0.11:8000/v1")).toBe(true);
  expect(isNewHost(emptied, "http://")).toBe(false);
});

test("a change of kind keeps a typed address", () => {
  const typed = { ...newForm("vllm", "e"), base_url: "http://gpu:8000/v1" };
  expect(withKind(typed, "sglang", false).base_url).toBe("http://gpu:8000/v1");
  expect(withKind(typed, "openai", false).base_url).toBe("https://api.openai.com/v1");
});

test("a stored key is kept, replaced or removed, and a self-hosted server follows", () => {
  const [, , local] = golden.providers;
  const form = formOf({ ...local!.endpoints[0]!, has_api_key: true, auth_style: "bearer" });
  expect(form.max_running).toBe("8");

  const kept = toUpdate(form);
  expect("api_key" in kept).toBe(false);
  expect(kept).toMatchObject({ auth_style: "bearer", max_running: 8, weight: 2 });

  expect(toUpdate(withKey(form, { api_key: "new" }, true))).toMatchObject({
    api_key: "new",
    auth_style: "bearer",
  });
  expect(toUpdate(withKey(form, { remove_key: true }, true))).toMatchObject({
    api_key: null,
    auth_style: "none",
  });
  // A chosen header, as a proxy in front of the server wants it, outlives a new key.
  const proxied = { ...form, auth_style: "x-api-key" as const };
  expect(withKey(proxied, { api_key: "new" }, true).auth_style).toBe("x-api-key");
});
