// @vitest-environment jsdom
import type { ApiErrorBody } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

import { queryClient } from "../../api/query";
import { Prices } from "./Prices";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

test("saves the edited rows together, marks the refused one and keeps what was typed", async () => {
  const sent: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method !== "PUT") {
      return Response.json(url.endsWith("providers") ? golden.providers : golden.models);
    }
    // The tunnel drops under the second save.
    if (sent.length > 0) throw new TypeError("connection lost");
    sent.push(JSON.parse(init.body as string));
    const error = { code: "invalid_price", message: "This price is too large", model_id: 3 };
    return Response.json({ error } satisfies { error: Partial<ApiErrorBody["error"]> }, { status: 400 });
  });
  const user = userEvent.setup();
  render(
    <QueryClientProvider client={queryClient}>
      <Prices />
    </QueryClientProvider>,
  );

  const input = (label: string) => screen.getByRole<HTMLInputElement>("textbox", { name: label });
  await screen.findByRole("textbox", { name: "Input price of gpt-5" });
  // Unpublished models are not priced here.
  expect(screen.queryByText("text-embedding-3-large")).toBeNull();

  await user.clear(input("Cache write price of claude-sonnet-4-5"));
  await user.type(input("Input price of qwen3-coder"), "0.5");
  await user.type(input("Output price of qwen3-coder"), "0");
  await user.click(screen.getByRole("button", { name: "Save 2 changed" }));

  await screen.findByRole("alert");
  expect(sent).toStrictEqual([
    [
      {
        model_id: 2,
        price_in: 3_000_000,
        price_cache_read: 300_000,
        price_cache_write: null,
        price_out: 15_000_000,
      },
      {
        model_id: 3,
        price_in: 500_000,
        price_cache_read: null,
        price_cache_write: null,
        price_out: 0,
      },
    ],
  ]);
  const marked = screen
    .getAllByRole("row")
    .filter((row) => within(row).queryByText("This price is too large"));
  expect(marked).toEqual([input("Input price of qwen3-coder").closest("tr")]);
  expect(input("Input price of qwen3-coder").value).toBe("0.5");
  expect(screen.getByRole("button", { name: "Save 2 changed" })).toHaveProperty("disabled", false);
  const alert = () => screen.getByRole("alert").textContent;
  expect(alert()).toBe("Nothing was saved: This price is too large");

  // Another row changes: the refusal stands. Touched rows stay whatever the filter says.
  await user.type(input("Output price of claude-sonnet-4-5"), "1");
  await user.type(screen.getByLabelText("Filter models"), "claude");
  expect(screen.queryByRole("textbox", { name: "Input price of gpt-5" })).toBeNull();
  expect(input("Output price of qwen3-coder").value).toBe("0");
  expect(alert()).toContain("This price is too large");

  // The refused row changes: the refusal goes.
  await user.type(input("Input price of qwen3-coder"), "5");
  expect(screen.queryByText(/This price is too large/)).toBeNull();

  // Without an answer nobody knows whether it was saved.
  await user.click(screen.getByRole("button", { name: "Save 2 changed" }));
  await screen.findByRole("alert");
  expect(alert()).toBe("GateKeeper cannot be reached. Is the tunnel connected?");
});

test("a refusal for missing prices marks the sent rows that lack one", async () => {
  const message = "A global model can be published only with all four prices.";
  const priced = golden.models.map((model) => ({
    ...model,
    price_in: 1_000_000,
    price_cache_read: 1_000_000,
    price_cache_write: 1_000_000,
    price_out: 1_000_000,
  }));
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method !== "PUT") {
      return Response.json(url.endsWith("providers") ? golden.providers : priced);
    }
    return Response.json({ error: { code: "prices_missing", message } }, { status: 409 });
  });
  const user = userEvent.setup();
  render(
    <QueryClientProvider client={queryClient}>
      <Prices />
    </QueryClientProvider>,
  );

  const input = (label: string) => screen.getByRole<HTMLInputElement>("textbox", { name: label });
  await screen.findByRole("textbox", { name: "Input price of gpt-5" });
  await user.clear(input("Output price of gpt-5"));
  await user.type(input("Input price of qwen3-coder"), "5");
  await user.click(screen.getByRole("button", { name: "Save 2 changed" }));
  await screen.findByRole("alert");
  const marked = screen.getAllByRole("row").filter((row) => within(row).queryByText(message));
  expect(marked).toEqual([input("Output price of gpt-5").closest("tr")]);

  // A row that lacks nothing changes: the refusal stands. The marked one changes: it goes.
  await user.type(input("Output price of qwen3-coder"), "1");
  expect(screen.getByRole("alert").textContent).toContain(message);
  await user.type(input("Output price of gpt-5"), "2");
  expect(screen.queryByRole("alert")).toBeNull();
});
