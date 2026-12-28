// @vitest-environment jsdom
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { ApiError, api } from "./client";
import { Loaded } from "./Loaded";
import { queryClient, useGet } from "./query";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.restoreAllMocks();
});

function Name() {
  return <Loaded query={useGet<string>("name")}>{(name) => <input defaultValue={name} />}</Loaded>;
}

test("a failed refetch says that the data is old, and what was typed below it stays", async () => {
  const get = vi.spyOn(api, "get").mockResolvedValue("alice");
  render(<Name />, {
    wrapper: ({ children }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    ),
  });
  const input = await screen.findByRole<HTMLInputElement>("textbox");
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.change(input, { target: { value: "draft" } });

  get.mockRejectedValue(new ApiError(503, "down"));
  await act(() => queryClient.refetchQueries());
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("down What is shown below is not current.");
  expect(screen.getByRole("textbox")).toBe(input);

  get.mockResolvedValue("alice");
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  expect(screen.getByRole("textbox")).toBe(input);
  expect(input.value).toBe("draft");
});
