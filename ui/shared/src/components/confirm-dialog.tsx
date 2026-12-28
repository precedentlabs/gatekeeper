import type { ReactNode } from "react";

import { Dialog, DialogContent, DialogDescription, DialogTitle } from "./dialog";
import { ActionFooter, useDialogAction } from "./dialog-action";

type ConfirmDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  /** What is lost. */
  description: ReactNode;
  /** The verb on the button, such as "Delete user". */
  action: string;
  /** A rejection keeps the dialog open and shows its message. */
  onConfirm: () => Promise<unknown>;
};

/** Asks before a destructive action and stays open until it has succeeded. */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  action,
  onConfirm,
}: ConfirmDialogProps) {
  const { pending, error, run, reset } = useDialogAction(onConfirm, () => onOpenChange(false));

  function change(next: boolean) {
    if (pending) return;
    reset();
    onOpenChange(next);
  }

  return (
    <Dialog open={open} onOpenChange={change}>
      <DialogContent role="alertdialog">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
        <ActionFooter
          variant="danger"
          action={action}
          pending={pending}
          error={error}
          onCancel={() => change(false)}
          onClick={() => void run()}
        />
      </DialogContent>
    </Dialog>
  );
}
