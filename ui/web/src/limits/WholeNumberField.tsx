import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import type { ReactNode } from "react";

/** Digits only, from `min` to `max`. */
export const isWholeNumber = (text: string, min: number, max: number) =>
  /^\d+$/.test(text) && Number(text) >= min && Number(text) <= max;

type WholeNumberFieldProps = {
  label: string;
  help: ReactNode;
  min: number;
  max: number;
  value: string;
  readOnly?: boolean;
  onChange: (value: string) => void;
};

/** A field for a whole number in a range; it says so while what is typed is none. */
export function WholeNumberField({ label, help, min, max, value, readOnly, onChange }: WholeNumberFieldProps) {
  return (
    <Field
      label={label}
      help={help}
      error={isWholeNumber(value, min, max) ? undefined : `A whole number from ${min} to ${max}`}
    >
      {(control) => (
        <Input
          {...control}
          type="number"
          inputMode="numeric"
          min={min}
          max={max}
          className="w-28"
          value={value}
          readOnly={readOnly}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
    </Field>
  );
}
