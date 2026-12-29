// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, expect, test } from "vitest";

import "../jsdom-stubs";
import { Dialog, DialogContent, DialogTitle } from "./dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "./dropdown-menu";
import { FormDialog } from "./form-dialog";

afterEach(cleanup);

test("closing a dialog opened from a menu returns the focus to the menu's button", async () => {
  function Host() {
    const [open, setOpen] = useState(false);
    return (
      <>
        <DropdownMenu>
          <DropdownMenuTrigger>More</DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem onSelect={() => setOpen(true)}>Edit</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent aria-describedby={undefined}>
            <DialogTitle>Edit</DialogTitle>
          </DialogContent>
        </Dialog>
      </>
    );
  }
  const user = userEvent.setup();
  render(<Host />);
  const opener = screen.getByRole("button", { name: "More" });

  opener.focus();
  await user.keyboard("{Enter}");
  (await screen.findByRole("menuitem", { name: "Edit" })).focus();
  await user.keyboard("{Enter}");
  await screen.findByRole("dialog");
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));
});

test("closing returns the focus to the opener, also after one dialog hands over", async () => {
  function Host() {
    const [creating, setCreating] = useState(false);
    const [created, setCreated] = useState(false);
    return (
      <>
        <button type="button" onClick={() => setCreating(true)}>
          New user
        </button>
        {creating && (
          <FormDialog
            title="New user"
            action="Create"
            onSubmit={async () => setCreated(true)}
            onClose={() => setCreating(false)}
          >
            <input aria-label="Username" autoFocus />
          </FormDialog>
        )}
        <Dialog open={created} onOpenChange={setCreated}>
          <DialogContent aria-describedby={undefined}>
            <DialogTitle>Invite</DialogTitle>
          </DialogContent>
        </Dialog>
      </>
    );
  }
  const user = userEvent.setup();
  render(<Host />);
  const opener = screen.getByRole("button", { name: "New user" });

  await user.click(opener);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));

  await user.click(opener);
  await user.click(screen.getByRole("button", { name: "Create" }));
  await screen.findByRole("dialog", { name: "Invite" });
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));
});
