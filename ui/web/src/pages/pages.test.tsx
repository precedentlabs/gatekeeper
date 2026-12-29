// @vitest-environment jsdom
import type { MyModel, UsageBucket } from "@gatekeeper/shared/api";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactElement } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { api } from "../api/client";
import { queryClient } from "../api/query";
import { Usage } from "./admin/Usage";
import { Connect } from "./user/Connect";
import { Models } from "./user/Models";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const open = (page: ReactElement) =>
  render(<QueryClientProvider client={queryClient}>{page}</QueryClientProvider>);

test("an open Models page drops a path that is gone, also one of two of the same policy", async () => {
  vi.useFakeTimers();
  const path = { policy: "Engineering", rpm: null, concurrency: null, open_now: true, opens_at: null };
  const model = (paths: MyModel["paths"]): MyModel[] => [
    { id: 1, public_name: "m", display_name: "M", description: "", provider: "p", paths },
  ];
  const get = vi.spyOn(api, "get");
  get.mockResolvedValue(model([{ ...path, qos: "high" }, { ...path, qos: "low" }]));
  const { container } = open(<Models />);
  const rows = () => [...container.querySelectorAll("tbody tr")].map((row) => row.textContent);
  await act(() => vi.advanceTimersByTimeAsync(100));
  expect(rows()).toEqual([
    "EngineeringUnlimitedUnlimitedOpenHigh",
    "EngineeringUnlimitedUnlimitedOpenLow",
  ]);
  get.mockResolvedValue(model([{ ...path, policy: "Other", qos: "normal" }]));
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(rows()).toEqual(["OtherUnlimitedUnlimitedOpenNormal"]);
});

const token = { provider_id: 1, provider: "openai", has_access: true };

test.each([
  ["one is missing", [{ ...token, set_at: null }], "No model can be used yet. Set the token above."],
  [
    "all are set",
    [{ ...token, set_at: 1_798_455_600_000 }],
    "No policy gives you access to a model yet. Ask an admin.",
  ],
  ["their list cannot be read", null, "No model can be used yet."],
])("without a model the Models page says what would help: %s", async (_, tokens, text) => {
  vi.stubGlobal("fetch", async (url: string) => {
    if (!url.endsWith("tokens")) return Response.json([]);
    if (tokens) return Response.json(tokens);
    return Response.json({ error: { message: "Broken." } }, { status: 400 });
  });
  open(<Models />);
  await screen.findByText(tokens ? "openai" : "Broken.");
  await screen.findByText(text);
  const headings = screen.getAllByRole("heading").map((heading) => heading.textContent);
  expect(headings).toEqual(["Models", "Provider tokens"]);
});

test("Connect offers the agent setup first, and each text is copied in one click", async () => {
  const user = userEvent.setup();
  open(<Connect />);
  const { origin } = window.location;
  const url = `${origin}/gatekeeper/skill.md`;
  const copied = async (name: string) => {
    await user.click(screen.getByRole("button", { name }));
    return navigator.clipboard.readText();
  };
  expect(screen.getAllByRole("heading")[1]?.textContent).toBe("Set up with an AI agent");
  expect(await copied("Copy agent skill URL")).toBe(url);
  expect(await copied("Copy the sentence for your agent")).toBe(
    `Read ${url} and set up GateKeeper in this tool.`,
  );
  expect(await copied("Copy Codex settings")).toContain(`base_url = "${origin}/v1"`);
  expect(await copied("Copy Claude Code settings")).toContain(`"ANTHROPIC_BASE_URL": "${origin}"`);
  expect(await copied("Copy OpenAI SDK settings")).toContain(`OPENAI_BASE_URL=${origin}/v1\n`);
  const view = screen.getByRole("link", { name: "View the text" });
  expect(view.getAttribute("href")).toBe("/gatekeeper/skill.md");
});

test("usage without a name can be chosen like any other row", async () => {
  const bucket = (key: string | null, requests: number): UsageBucket => ({
    ts: new Date().setHours(0, 0, 0, 0),
    key,
    requests,
    tok_in: requests,
    tok_cache_read: 0,
    tok_cache_write: 0,
    tok_out: 0,
    cost_nusd: 0,
    queued_ms: 0,
  });
  vi.spyOn(api, "get").mockResolvedValue([bucket("vllm", 5), bucket(null, 3)]);
  open(<Usage />);
  const requests = () => screen.getAllByRole("heading", { name: "Requests" })[0]!.nextSibling;
  const unknown = await screen.findByRole("button", { name: "Unknown", pressed: false });
  expect(requests()?.textContent).toBe("8");
  fireEvent.click(unknown);
  expect(requests()?.textContent).toBe("3");
  fireEvent.click(screen.getByRole("button", { name: "Unknown", pressed: true }));
  expect(requests()?.textContent).toBe("8");
});
