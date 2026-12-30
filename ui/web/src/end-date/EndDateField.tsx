import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { formatDateTime } from "@gatekeeper/shared/format";

import { dateInput, midnightOf } from "../api/usage";

const dayOf = (at: number | null) => (at === null ? "" : dateInput.format(at));

/** Whether an end date has come; `null` is no end. */
export const isOver = (at: number | null) => at !== null && at <= Date.now();

/**
 * When access ends with `day` picked in [`EndDateField`]: the last millisecond of that day in the
 * browser's time zone, `null` without one. Without a pick, or with the stored day, the stored time
 * stays: it may end that day in another time zone.
 */
export function endsAt(stored: number | null, day: string | undefined): number | null {
  if (day === undefined || day === dayOf(stored)) return stored;
  return day ? midnightOf(day, 1) - 1 : null;
}

type EndDateFieldProps = {
  stored: number | null;
  /** The value of the date input once it was touched. */
  day: string | undefined;
  onChange: (day: string) => void;
};

/** The last day of an access that can end. */
export function EndDateField({ stored, day, onChange }: EndDateFieldProps) {
  const end = endsAt(stored, day);
  return (
    <Field label="Access ends" help={end === null ? "Access has no end." : `Until ${formatDateTime(end)}.`}>
      {(control) => (
        <Input
          {...control}
          type="date"
          max="9999-12-29"
          className="w-40"
          value={day ?? dayOf(stored)}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
    </Field>
  );
}
