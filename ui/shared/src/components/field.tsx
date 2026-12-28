import { type ReactNode, useId } from "react";

type ControlProps = {
  id: string;
  "aria-describedby": string | undefined;
  "aria-invalid": boolean;
};

type FieldProps = {
  label: string;
  help?: ReactNode;
  /** Replaces the help text and is announced when it appears. */
  error?: string;
  /** Renders the control, which must take the given props. */
  children: (control: ControlProps) => ReactNode;
};

export function Field({ label, help, error, children }: FieldProps) {
  const id = useId();
  const noteId = `${id}-note`;
  const note = error || help;
  return (
    <div className="flex min-w-0 flex-col items-start gap-1.5">
      <label htmlFor={id} className="text-label font-medium text-muted">
        {label}
      </label>
      {children({
        id,
        "aria-describedby": note ? noteId : undefined,
        "aria-invalid": Boolean(error),
      })}
      {error ? (
        <p id={noteId} role="alert" className="text-label text-danger">
          {error}
        </p>
      ) : (
        help && (
          <p id={noteId} className="max-w-[72ch] text-label text-muted">
            {help}
          </p>
        )
      )}
    </div>
  );
}
