import type { Limit } from "@gatekeeper/shared/api";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { formatCount } from "@gatekeeper/shared/format";
import { useState } from "react";

/** The server stores a 32-bit number. */
const MAX = 2 ** 32 - 1;

const parse = (text: string) => {
  const limit = Number(text);
  return /^\d+$/.test(text) && limit >= 1 && limit <= MAX ? limit : null;
};

type LimitFieldProps = {
  label: string;
  value: Limit | null;
  /** The number a new limit starts with. */
  initial: number;
  onChange: (value: Limit | null) => void;
};

export function LimitField({ label, value, initial, onChange }: LimitFieldProps) {
  // What is typed, and the limit it replaces: that one stays in the policy while the text is invalid.
  const [typed, setTyped] = useState<{ text: string; before: number }>();
  const isInvalid = typed !== undefined && parse(typed.text) === null;
  const mode = value === null ? "inherit" : value === "unlimited" ? value : "value";
  return (
    <Field
      label={label}
      error={isInvalid ? `Enter a whole number from 1 to ${formatCount(MAX)}.` : undefined}
    >
      {({ id, ...note }) => (
        <div className="flex w-full gap-2">
          <Select
            value={mode}
            onValueChange={(next) =>
              onChange(next === "inherit" ? null : next === "unlimited" ? next : initial)
            }
          >
            <SelectTrigger id={id} className="min-w-28 flex-1">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="inherit">Inherit</SelectItem>
              <SelectItem value="unlimited">Unlimited</SelectItem>
              <SelectItem value="value">Value</SelectItem>
            </SelectContent>
          </Select>
          {typeof value === "number" && (
            <Input
              type="number"
              min={1}
              max={MAX}
              step={1}
              aria-label={`${label}, value`}
              className="flex-1"
              value={typed?.text ?? value}
              onChange={({ target }) => {
                const before = typed?.before ?? value;
                setTyped({ text: target.value, before });
                onChange(parse(target.value) ?? before);
              }}
              onBlur={() => setTyped(undefined)}
              {...note}
            />
          )}
        </div>
      )}
    </Field>
  );
}
