// @vitest-environment jsdom
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { expect, test, vi } from "vitest";

import { ConfirmDialog } from "./confirm-dialog";

test("stays open while running and after a failure, closes on success", async () => {
  const first = Promise.withResolvers<void>();
  const onConfirm = vi
    .fn<() => Promise<void>>()
    .mockReturnValueOnce(first.promise)
    .mockResolvedValueOnce();
  function Host() {
    const [open, setOpen] = useState(true);
    return (
      <ConfirmDialog
        open={open}
        onOpenChange={setOpen}
        title="Delete key"
        description="The key stops working at once."
        action="Delete"
        onConfirm={onConfirm}
      />
    );
  }
  const user = userEvent.setup();
  render(<Host />);

  const confirm = screen.getByRole("button", { name: "Delete" });
  await user.click(confirm);
  await user.click(confirm);
  await user.keyboard("{Escape}");
  expect(onConfirm).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("alertdialog")).not.toBeNull();

  first.reject(new Error("This is the last admin key"));
  expect((await screen.findByRole("alert")).textContent).toBe("This is the last admin key");
  expect(screen.queryByRole("alertdialog")).not.toBeNull();

  await user.click(confirm);
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(onConfirm).toHaveBeenCalledTimes(2);
});
