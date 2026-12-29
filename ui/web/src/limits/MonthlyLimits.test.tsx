// @vitest-environment jsdom
import type { MonthlyLimit } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";

import { queryClient } from "../api/query";
import { Banner } from "./Banner";
import { MonthlyLimits } from "./MonthlyLimits";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const page = (
  <QueryClientProvider client={queryClient}>
    <Banner />
    <MonthlyLimits />
  </QueryClientProvider>
);

async function show(limits: MonthlyLimit[]) {
  vi.stubGlobal("fetch", async () => Response.json(limits));
  render(page);
  await waitFor(() => expect(queryClient.getQueryData(["me/budgets"])).toBeDefined());
}

const [mine, organizations, organizationsUsedUp] = golden.monthly_limits;

test("the banner names the limits to act on, the list all of them with their use", async () => {
  await show(golden.monthly_limits);

  const banner = await screen.findByRole("region", { name: "Monthly limits" });
  const notices = [...banner.querySelectorAll("p")].map((notice) => notice.textContent);
  expect(notices).toEqual([
    expect.stringMatching(/^Your monthly budget of “engineering” has reached its warning level: \$41\.2 of \$50 used\./),
    expect.stringMatching(/^Your organization's monthly output token limit of “openai” is used up\./),
  ]);

  const rows = screen.getAllByRole("listitem").map((row) => within(row));
  expect(rows).toHaveLength(3);
  for (const [i, amounts] of [
    "$41.2 of $50",
    "$103.14 of $2000",
    "5,000,412 of 5,000,000 tokens",
  ].entries()) {
    expect(rows[i]!.getByText(amounts)).toBeDefined();
    expect(rows[i]!.getByText(/^Month ends /)).toBeDefined();
  }
  expect(rows[0]!.queryByText("organization")).toBeNull();
  expect(rows[1]!.getByText("organization")).toBeDefined();
});

test.each<[string, MonthlyLimit[], number]>([
  ["all limits ok", [organizations!], 1],
  ["no limits", [], 0],
])("with %s there is no banner", async (_, limits, listed) => {
  await show(limits);
  expect(screen.queryByRole("region", { name: "Monthly limits" })).toBeNull();
  expect(screen.queryAllByRole("listitem")).toHaveLength(listed);
  expect(screen.queryByRole("heading", { name: "Monthly limits" }) !== null).toBe(listed > 0);
});

test("each notice has the colour of its state", async () => {
  await show([mine!, organizationsUsedUp!]);
  const banner = await screen.findByRole("region", { name: "Monthly limits" });
  const [warning, usedUp] = banner.querySelectorAll("p");
  expect(warning!.className).toContain("bg-warning");
  expect(usedUp!.className).toContain("bg-danger");
});

test("a notice that appears later or changes its state is announced, a grown amount is not", async () => {
  await show([organizations!]);
  // The region is there before its first notice, and reads only what is added to it.
  const live = document.querySelector("[aria-live]")!;
  expect(live.getAttribute("aria-relevant")).toBe("additions");
  const poll = async (limit: MonthlyLimit, says: string) => {
    vi.stubGlobal("fetch", async () => Response.json([limit]));
    await act(() => queryClient.invalidateQueries());
    const banner = await screen.findByRole("region", { name: "Monthly limits" });
    expect(banner.parentElement).toBe(live);
    await waitFor(() => expect(banner.textContent).toContain(says));
    return banner.querySelector("p");
  };
  const notice = await poll(mine!, "$41.2 of");
  expect(await poll({ ...mine!, used: 41_420_000 }, "$41.42 of")).toBe(notice);
  expect(await poll({ ...mine!, used: mine!.limit, state: "used_up" }, "is used up")).not.toBe(notice);
});

test("the card of a failed request stays in its place while it is tried again", async () => {
  let calls = 0;
  vi.stubGlobal("fetch", async () => {
    // The tunnel client holds a request for up to 30 s before its 503.
    if (calls++ > 0) await new Promise(() => {});
    return Response.json({ error: { message: "down" } }, { status: 503 });
  });
  render(page);
  const card = () => screen.queryByRole("heading", { name: "Monthly limits" });
  // Nothing holds its place before the first answer.
  expect(card()).toBeNull();

  await userEvent.click(await screen.findByRole("button", { name: "Try again" }));
  await waitFor(() => expect(screen.getByRole("status").textContent).toBe("Loading"));
  expect(card()).not.toBeNull();
});
