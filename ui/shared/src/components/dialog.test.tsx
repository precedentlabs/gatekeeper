// @vitest-environment jsdom
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, expect, test, vi } from "vitest";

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

test.each([
  ["opener", "group"],
  ["row", "main"],
])("a deleted %s leaves the focus to the %s around it", async (gone, around) => {
  function Host() {
    const [open, setOpen] = useState(false);
    const [deleted, setDeleted] = useState(false);
    return (
      <>
        <main>
          {!(deleted && gone === "row") && (
            <div role="group" aria-label="Row" tabIndex={-1}>
              {!deleted && (
                <button type="button" onClick={() => setOpen(true)}>
                  Remove
                </button>
              )}
            </div>
          )}
        </main>
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent aria-describedby={undefined}>
            <DialogTitle>Remove</DialogTitle>
            <button
              type="button"
              onClick={() => {
                setDeleted(true);
                setOpen(false);
              }}
            >
              Confirm
            </button>
          </DialogContent>
        </Dialog>
      </>
    );
  }
  const user = userEvent.setup();
  render(<Host />);
  const opener = screen.getByRole("button", { name: "Remove" });

  await user.click(opener);
  await user.keyboard("{Escape}");
  await waitFor(() => expect(document.activeElement).toBe(opener));

  await user.click(opener);
  await user.click(screen.getByRole("button", { name: "Confirm" }));
  const back = screen.getByRole(around);
  await waitFor(() => expect(document.activeElement).toBe(back));

  // Only `<main>` stops being focusable, so that a click on its text does not focus it.
  await user.tab();
  expect(document.activeElement).not.toBe(back);
  expect(back.hasAttribute("tabindex")).toBe(around === "group");
});

test("a click beside a form leaves it open, Escape closes it", async () => {
  const onClose = vi.fn();
  // Radix blocks pointer events on the page behind a dialog.
  const user = userEvent.setup({ pointerEventsCheck: 0 });
  render(
    <FormDialog title="Edit" action="Save" onSubmit={async () => {}} onClose={onClose}>
      <input aria-label="Name" />
    </FormDialog>,
  );

  await user.click(document.body);
  expect(onClose).not.toHaveBeenCalled();
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledOnce();
});
