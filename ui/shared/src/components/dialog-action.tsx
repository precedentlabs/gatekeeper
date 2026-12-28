import { type ComponentProps, useState } from "react";

import { Button } from "./button";
import { DialogFooter } from "./dialog";

/** Runs the action of a dialog, once at a time; a rejection becomes the dialog's message. */
export function useDialogAction(action: () => Promise<unknown>, onDone: () => void) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();

  async function run() {
    if (pending) return;
    setPending(true);
    setError(undefined);
    try {
      await action();
      onDone();
    } catch (reason) {
      // Tauri commands reject with plain text.
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setPending(false);
    }
  }

  return { pending, error, run, reset: () => setError(undefined) };
}

type ActionFooterProps = Pick<ComponentProps<typeof Button>, "type" | "variant" | "onClick"> & {
  /** The verb on the button. */
  action: string;
  pending: boolean;
  error: string | undefined;
  onCancel: () => void;
};

/** The message of a failed run above the Cancel and action buttons. */
export function ActionFooter({ action, pending, error, onCancel, ...button }: ActionFooterProps) {
  return (
    <>
      {error !== undefined && (
        <p role="alert" className="text-danger">
          {error}
        </p>
      )}
      <DialogFooter>
        <Button disabled={pending} onClick={onCancel}>
          Cancel
        </Button>
        {/* Not `disabled` while pending: that would drop the keyboard focus. */}
        <Button
          {...button}
          aria-disabled={pending}
          aria-busy={pending}
          className="aria-disabled:opacity-45"
        >
          {action}
        </Button>
      </DialogFooter>
    </>
  );
}
