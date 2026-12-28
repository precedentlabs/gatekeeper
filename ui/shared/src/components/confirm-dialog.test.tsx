// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type ReactNode, useState } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { ConfirmButton } from "./confirm-button";
import { ConfirmDialog } from "./confirm-dialog";
import { FormDialog } from "./form-dialog";

afterEach(cleanup);

type Run = () => Promise<unknown>;

test.each<[string, string, unknown, (run: Run, close: () => void) => ReactNode]>([
  [
    "ConfirmDialog",
    "alertdialog",
    new Error("This is the last admin key"),
    (run, close) => (
      <ConfirmDialog
        open
        onOpenChange={(open) => !open && close()}
        title="Delete key"
        description="The key stops working at once."
        action="Delete"
        onConfirm={run}
      />
    ),
  ],
  [
    "FormDialog",
    "dialog",
    // Tauri commands reject with plain text.
    "This is the last admin key",
    (run, close) => (
      <FormDialog title="Delete key" action="Delete" onSubmit={run} onClose={close}>
        {null}
      </FormDialog>
    ),
  ],
])("%s stays open while running and after a failure", async (name, role, reason, dialog) => {
  const first = Promise.withResolvers<void>();
  const run = vi.fn<Run>().mockReturnValueOnce(first.promise).mockResolvedValueOnce(undefined);
  function Host() {
    const [open, setOpen] = useState(true);
    return open && dialog(run, () => setOpen(false));
  }
  const user = userEvent.setup();
  render(<Host />);

  const confirm = screen.getByRole("button", { name: "Delete" });
  await user.click(confirm);
  await user.click(confirm);
  await user.keyboard("{Escape}");
  expect(run, name).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole(role), name).not.toBeNull();

  first.reject(reason);
  expect((await screen.findByRole("alert")).textContent, name).toBe("This is the last admin key");
  expect(screen.queryByRole(role), name).not.toBeNull();

  await user.click(confirm);
  await waitFor(() => expect(screen.queryByRole(role), name).toBeNull());
  expect(run, name).toHaveBeenCalledTimes(2);
});

test("a ConfirmButton keeps its question while the screen changes under the answer", async () => {
  const answer = Promise.withResolvers<void>();
  const button = (admin: boolean) => (
    <ConfirmButton
      label="Change"
      title={admin ? "Remove admin rights" : "Make this an admin key"}
      description="Its tunnel drops at once."
      action="Confirm"
      onConfirm={() => answer.promise}
    />
  );
  const user = userEvent.setup();
  const view = render(button(false));
  await user.click(screen.getByRole("button", { name: "Change" }));
  await user.click(screen.getByRole("button", { name: "Confirm" }));

  // The write refreshes the row before the dialog closes.
  view.rerender(button(true));
  expect(screen.queryByRole("alertdialog", { name: "Make this an admin key" })).not.toBeNull();

  await act(async () => answer.resolve());
  await user.click(screen.getByRole("button", { name: "Change" }));
  expect(screen.queryByRole("alertdialog", { name: "Remove admin rights" })).not.toBeNull();
});
