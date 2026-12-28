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

test("saves only the changed rows, marks the refused one and keeps what was typed", async () => {
  const sent: unknown[] = [];
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    if (init.method !== "PUT") return Response.json(golden.prices);
    // The tunnel drops under the second save.
    if (sent.length > 0) throw new TypeError("connection lost");
    sent.push(JSON.parse(init.body as string));
    const error = { code: "invalid_price", message: "This price is too large", model_id: 3, endpoint_id: 4 };
    return Response.json({ error } satisfies { error: Partial<ApiErrorBody["error"]> }, { status: 400 });
  });
  const user = userEvent.setup();
  render(
    <QueryClientProvider client={queryClient}>
      <Prices />
    </QueryClientProvider>,
  );

  const input = (label: string) => screen.getByRole<HTMLInputElement>("textbox", { name: label });
  await screen.findByRole("textbox", { name: "Input price of gpt-5 on openai" });
  // Unpublished models are not priced here.
  expect(screen.queryByText("text-embedding-3-large")).toBeNull();

  await user.type(input("Input price of qwen3-coder on gpu-2"), "0.5");
  await user.type(input("Output price of qwen3-coder on gpu-2"), "0");
  await user.click(screen.getByRole("button", { name: "Save 1 changed" }));

  await screen.findByRole("alert");
  expect(sent).toStrictEqual([
    [
      {
        model_id: 3,
        endpoint_id: 4,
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
  expect(marked).toEqual([input("Input price of qwen3-coder on gpu-2").closest("tr")]);
  expect(input("Input price of qwen3-coder on gpu-2").value).toBe("0.5");
  expect(screen.getByRole("button", { name: "Save 1 changed" })).toHaveProperty("disabled", false);
  const alert = () => screen.getByRole("alert").textContent;
  expect(alert()).toBe("Nothing was saved: This price is too large");

  // Another row changes: the refusal stands. Touched rows stay whatever the filter says.
  await user.type(input("Output price of qwen3-coder on gpu-1"), "1");
  await user.type(screen.getByLabelText("Filter models"), "claude");
  expect(screen.queryByRole("textbox", { name: "Input price of gpt-5 on openai" })).toBeNull();
  expect(input("Output price of qwen3-coder on gpu-1").value).toBe("01");
  expect(alert()).toContain("This price is too large");

  // The refused row changes: the refusal goes.
  await user.type(input("Input price of qwen3-coder on gpu-2"), "5");
  expect(screen.queryByText(/This price is too large/)).toBeNull();

  // Without an answer nobody knows whether it was saved.
  await user.click(screen.getByRole("button", { name: "Save 2 changed" }));
  await screen.findByRole("alert");
  expect(alert()).toBe("GateKeeper cannot be reached. Is the tunnel connected?");
});
