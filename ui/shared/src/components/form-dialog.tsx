import { type ReactNode, useState } from "react";

import { Dialog, DialogContent, DialogDescription, DialogTitle } from "./dialog";
import { ActionFooter, useDialogAction } from "./dialog-action";

type FormDialogProps = {
  title: string;
  description?: ReactNode;
  /** The verb on the submit button. */
  action: string;
  /** A rejection keeps the dialog open with its message and the typed values. */
  onSubmit: () => Promise<unknown>;
  onClose: () => void;
  className?: string;
  /** What the message of a failed submit is about, such as a pasted text; it goes when this changes. */
  errorFor?: string;
  children: ReactNode;
};

/** A form in a dialog; mount it to open it, so every opening starts from fresh values. */
export function FormDialog({
  title,
  description,
  action,
  onSubmit,
  onClose,
  className,
  errorFor,
  children,
}: FormDialogProps) {
  const { pending, error, run, reset } = useDialogAction(onSubmit, onClose);
  const [about, setAbout] = useState(errorFor);
  if (about !== errorFor) {
    setAbout(errorFor);
    reset();
  }

  return (
    <Dialog open onOpenChange={(open) => !open && !pending && onClose()}>
      {/* A stray click must not discard what was typed, nor the second click of a double click close
          the form that the first one opened. */}
      <DialogContent
        className={className}
        onInteractOutside={(event) => event.preventDefault()}
        {...(description === undefined && { "aria-describedby": undefined })}
      >
        <DialogTitle>{title}</DialogTitle>
        {description !== undefined && <DialogDescription>{description}</DialogDescription>}
        <form
          onSubmit={(event) => {
            event.preventDefault();
            void run();
          }}
          className="flex flex-col gap-4"
        >
          {children}
          <ActionFooter
            type="submit"
            variant="primary"
            action={action}
            pending={pending}
            error={error}
            onCancel={onClose}
          />
        </form>
      </DialogContent>
    </Dialog>
  );
}
