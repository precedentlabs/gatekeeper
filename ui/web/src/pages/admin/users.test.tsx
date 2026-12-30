// @vitest-environment jsdom
import type { User, UserUpdate } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { queryClient } from "../../api/query";
import { describeTarget, toCatalog } from "../../policy/catalog";
import { Users } from "./Users";

// Its clocks change at midnight. Stubbed before the date formats are made.
vi.hoisted(() => vi.stubEnv("TZ", "America/Santiago"));

/** Noon, so that it is not the end of a day here. */
const STORED = Date.parse("2027-06-15T16:00Z");

let sent: UserUpdate[] = [];
let users: User[] = [];

beforeEach(() => {
  sent = [];
  users = golden.users.map((user) => ({ ...user, ends_at: STORED }));
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") {
      const change = JSON.parse(init.body as string) as UserUpdate;
      sent.push(change);
      users = users.map((user) => (url.endsWith(`/${user.id}`) ? { ...user, ...change } : user));
      return Response.json(users[0]);
    }
    if (url.endsWith("keys") || url.endsWith("tokens")) return Response.json([]);
    if (url.endsWith("seat-invites")) return Response.json([]);
    return Response.json(url.endsWith("groups") ? golden.groups : users);
  });
  render(
    <QueryClientProvider client={queryClient}>
      <Users />
    </QueryClientProvider>,
  );
});

/** Another admin changes every user, and the list is loaded again, as when the window gets the focus. */
async function changeMeanwhile(change: Partial<User>) {
  users = users.map((user) => ({ ...user, ...change }));
  await act(async () => {
    await queryClient.refetchQueries();
    // The queries tell the page in a timer of their own.
    await new Promise((done) => setTimeout(done));
  });
}

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

test.each(["alice", "carol"])("disabling or enabling %s keeps the end date", async (name) => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("switch", { name: `${name} enabled` }));
  const confirm = screen.queryByRole("button", { name: "Disable user" });
  if (confirm) await user.click(confirm);

  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]).toMatchObject({ enabled: name === "carol", ends_at: STORED });
});

test.each<[string, string | undefined, number | null]>([
  ["an untouched day keeps its time", undefined, STORED],
  ["a day of 25 hours", "2027-04-03", Date.parse("2027-04-04T03:59:59.999Z")],
  ["a day before a skipped midnight", "2027-09-04", Date.parse("2027-09-05T03:59:59.999Z")],
  ["no day", "", null],
])("the user sheet saves the end date: %s", async (_, day, expected) => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Keys and invites of bob" }));
  const field = screen.getByLabelText<HTMLInputElement>("Access ends");
  expect(field.value).toBe("2027-06-15");

  if (day !== undefined) fireEvent.change(field, { target: { value: day } });
  await user.click(screen.getByRole("button", { name: "Save" }));

  await waitFor(() => expect(sent).toHaveLength(1));
  expect(sent[0]!.ends_at).toBe(expected);
});

test.each([null, Date.parse("2027-07-25T16:00Z")])(
  "an untouched end date that is %s meanwhile is saved as that",
  async (ends_at) => {
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Keys and invites of bob" }));
    await changeMeanwhile({ ends_at });
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(sent).toHaveLength(1));
    expect(sent[0]!.ends_at).toBe(ends_at);
  },
);

test("the user sheet saves the groups that were edited, else those stored now", async () => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Keys and invites of bob" }));
  const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save" });
  const saved = async (group_ids: number[]) => {
    const n = sent.length;
    await user.click(save);
    await waitFor(() => expect(sent).toHaveLength(n + 1));
    expect(sent[n]!.group_ids).toEqual(group_ids);
    await waitFor(() => expect(save.disabled).toBe(false));
  };

  await changeMeanwhile({ group_ids: [2] });
  await saved([2]);
  await user.click(screen.getByRole("checkbox", { name: "interns" }));
  await changeMeanwhile({ group_ids: [1] });
  await saved([2, 3]);
  // What is saved is no longer an edit.
  await changeMeanwhile({ group_ids: [1] });
  await saved([1]);
});

test("a name typed while the sheet saves is kept", async () => {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Keys and invites of bob" }));
  const name = screen.getByLabelText<HTMLInputElement>("Display name");
  const save = screen.getByRole<HTMLButtonElement>("button", { name: "Save" });
  fireEvent.change(name, { target: { value: "Bo" } });
  // Both before the answer.
  fireEvent.click(save);
  fireEvent.change(name, { target: { value: "Bobby" } });

  await waitFor(() => expect(sent).toHaveLength(1));
  await waitFor(() => expect(save.disabled).toBe(false));
  expect(sent[0]!.display_name).toBe("Bo");
  expect(name.value).toBe("Bobby");
});

test("the users table and the policy editor say when access ends or has ended", async () => {
  const [past, future] = [Date.parse("2020-07-01T16:00Z"), Date.parse("2100-07-01T16:00Z")];
  await screen.findByRole("switch", { name: "bob enabled" });
  for (const [ends_at, row, detail] of [
    [null, "", "User · bob"],
    [past, "Access ended Jul 1, 2020", "User · bob · disabled"],
    [future, "Until Jul 1, 2100", "User · bob"],
  ] as const) {
    await changeMeanwhile({ ends_at });
    const enabled = screen.getByRole("switch", { name: "bob enabled" });
    expect(enabled.getAttribute("aria-checked"), row).toBe("true");
    expect(enabled.closest("td")!.textContent).toBe(row);
    const catalog = toCatalog(users, [], [], [], []);
    expect(describeTarget({ kind: "user", user_id: 2 }, catalog).detail, row).toBe(detail);
  }
});
