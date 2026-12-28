import { type ComponentProps, useState } from "react";

import { Button } from "./button";
import { ConfirmDialog } from "./confirm-dialog";

type ConfirmButtonProps = Pick<
  ComponentProps<typeof ConfirmDialog>,
  "title" | "description" | "action" | "onConfirm"
> & {
  label: string;
  /** Names the target for screen readers when the label alone repeats down a list. */
  name?: string;
};

/** A button for a destructive action, which asks before it runs. */
export function ConfirmButton({ label, name, ...confirm }: ConfirmButtonProps) {
  const [open, setOpen] = useState(false);
  // The question as it was asked: the write refreshes what is on screen before the dialog closes.
  const [asked, setAsked] = useState(confirm);
  return (
    <>
      <Button
        variant="danger"
        size="small"
        aria-label={name}
        onClick={() => {
          setAsked(confirm);
          setOpen(true);
        }}
      >
        {label}
      </Button>
      <ConfirmDialog open={open} onOpenChange={setOpen} {...asked} />
    </>
  );
}
