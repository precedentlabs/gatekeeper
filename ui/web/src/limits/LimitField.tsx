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
import { formatMicroUsd, parseUsd } from "@gatekeeper/shared/money";
import { useState } from "react";

import { isWholeNumber } from "./WholeNumberField";

/** What a limit counts: requests or calls, tokens, or money. */
export type LimitUnit = "count" | "tokens" | "usd";

/** The largest amount of each whole-number unit. The server stores a count in 32 bits. */
const MAX = {
  count: 2 ** 32 - 1,
  tokens: Number.MAX_SAFE_INTEGER,
};

type Parsed = { value: number } | { error: string };

/** The stored amount the text stands for (micro-USD for `usd`), or why it is none. */
function parse(unit: LimitUnit, text: string, min: number): Parsed {
  if (unit === "usd") {
    const parsed = parseUsd(text);
    if ("error" in parsed) return parsed;
    return parsed.micro ? { value: parsed.micro } : { error: "Enter an amount above 0." };
  }
  return isWholeNumber(text, min, MAX[unit])
    ? { value: Number(text) }
    : { error: `Enter a whole number from ${min} to ${formatCount(MAX[unit])}.` };
}

type LimitFieldProps = {
  label: string;
  unit: LimitUnit;
  /** The amount a new limit starts with, in the unit's stored form. */
  initial: number;
  /** The smallest whole number that may be set; money is above 0. */
  min?: number;
  /** Refused text remembered while the field is unmounted. */
  refused?: string;
} & (
  | {
      /** The limit may inherit from the level above: then `null` is "Inherit". */
      inherit: true;
      value: Limit | null;
      onChange: (value: Limit | null, refused?: string) => void;
    }
  | { inherit: false; value: Limit; onChange: (value: Limit, refused?: string) => void }
);

export function LimitField({
  label,
  unit,
  inherit,
  value,
  initial,
  min = 1,
  refused,
  onChange,
}: LimitFieldProps) {
  // What is typed, and the limit it replaces: that one stays stored while the text is invalid.
  // Refused text and its error stay when the field is left, and a form cannot be sent with it.
  const [typed, setTyped] = useState<{ text: string; before: number } | undefined>(() =>
    refused !== undefined && typeof value === "number"
      ? { text: refused, before: value }
      : undefined,
  );
  const parsed = typed && parse(unit, typed.text, min);
  const error = parsed && "error" in parsed ? parsed.error : undefined;
  const mode = value === null ? "inherit" : value === "unlimited" ? value : "value";
  const usd = unit === "usd";
  return (
    <Field label={label} error={error}>
      {({ id, ...note }) => (
        <div className="flex w-full gap-2">
          <Select
            value={mode}
            onValueChange={(next) => {
              setTyped(undefined);
              if (next !== "inherit") onChange(next === "unlimited" ? next : initial);
              else if (inherit) onChange(null);
            }}
          >
            <SelectTrigger id={id} className="min-w-28 flex-1">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {inherit && <SelectItem value="inherit">Inherit</SelectItem>}
              <SelectItem value="unlimited">Unlimited</SelectItem>
              <SelectItem value="value">Value</SelectItem>
            </SelectContent>
          </Select>
          {typeof value === "number" && (
            <Input
              {...(usd
                ? { type: "text", inputMode: "decimal" }
                : { type: "number", min, max: MAX[unit], step: 1 })}
              aria-label={`${label}, value`}
              className="flex-1"
              value={typed?.text ?? (usd ? formatMicroUsd(value) : value)}
              onChange={({ target }) => {
                const before = typed?.before ?? value;
                setTyped({ text: target.value, before });
                const next = parse(unit, target.value, min);
                if ("value" in next) onChange(next.value);
                else onChange(before, target.value);
              }}
              onBlur={() => !error && setTyped(undefined)}
              ref={(input) => input?.setCustomValidity(error ?? "")}
              {...note}
            />
          )}
        </div>
      )}
    </Field>
  );
}
