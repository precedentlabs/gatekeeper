import type { User } from "@gatekeeper/shared/api";

import { api, expect, join, test } from "../fixtures";

test("two people join with a seat code, and nobody once it is closed", async ({
  page,
  request,
}, testInfo) => {
  await page.goto("/gatekeeper/admin/users");
  await page.getByRole("button", { name: "Invite people" }).click();
  await page.getByRole("button", { name: "Several people (seats)" }).click();
  await page.getByRole("spinbutton", { name: "How many people" }).fill("3");
  await page.getByRole("checkbox", { name: "Research" }).check();
  await page.getByRole("button", { name: "Create seat code" }).click();
  const dialog = page.getByRole("dialog", { name: "Seat code" });
  const code = await dialog.getByText(/^gk2_/).innerText();
  await dialog.getByRole("button", { name: "Done" }).click();

  const joinAs = (first: string, last: string) => {
    const username = `${first}.${last}`.toLowerCase();
    const who = ["--first-name", first, "--last-name", last, "--username", username];
    return join(code, testInfo.outputPath(username), ...who);
  };
  for (const first of ["Kim", "Lou"]) {
    const said = await joinAs(first, "Seat");
    expect(said).toContain("You are joining Acme");
    expect(said).toContain(`Joined as acme/${first.toLowerCase()}.seat.`);
  }

  await page.reload();
  await expect(page.getByRole("row", { name: "Kim Seat" })).toContainText("Research");
  const seats = page.getByRole("row").filter({ hasText: "kim.seat" }).filter({ hasText: "2 of 3" });
  await expect(seats).toContainText("lou.seat");
  await seats.getByRole("button", { name: /^Close the seat code of/ }).click();
  const question = page.getByRole("alertdialog", { name: "Close seat code" });
  await question.getByRole("button", { name: "Close seat code" }).click();
  await expect(seats).toContainText("Closed");

  await expect(joinAs("Max", "Seat")).rejects.toThrow(/invite/);
  const users = await api<User[]>(request, "GET", "users");
  const joined = users.map(({ username }) => username).filter((name) => name.endsWith(".seat"));
  expect(joined.sort()).toEqual(["kim.seat", "lou.seat"]);
});
