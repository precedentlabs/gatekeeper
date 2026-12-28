import { type ReactNode, useState } from "react";

import { Button } from "./button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogTitle } from "./dialog";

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
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();

  function change(next: boolean) {
    if (pending) return;
    setError(undefined);
    onOpenChange(next);
  }

  async function confirm() {
    if (pending) return;
    setPending(true);
    setError(undefined);
    try {
      await onConfirm();
      onOpenChange(false);
    } catch (reason) {
      // Tauri commands reject with plain text.
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setPending(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={change}>
      <DialogContent role="alertdialog">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
        {error !== undefined && (
          <p role="alert" className="text-danger">
            {error}
          </p>
        )}
        <DialogFooter>
          <Button disabled={pending} onClick={() => change(false)}>
            Cancel
          </Button>
          {/* Not `disabled` while pending: that would drop the keyboard focus. */}
          <Button
            variant="danger"
            aria-disabled={pending}
            aria-busy={pending}
            className="aria-disabled:opacity-45"
            onClick={() => void confirm()}
          >
            {action}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
