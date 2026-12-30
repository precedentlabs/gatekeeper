import { Input } from "@gatekeeper/shared/components/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { formatDate } from "@gatekeeper/shared/format";
import { useState } from "react";

import { dateInput, midnight, type Range, resolveRange } from "../api/usage";

const PRESETS = { "24h": "Last 24 hours", "7d": "Last 7 days", "30d": "Last 30 days" };

/** "last 7 days", or the two dates of a custom range. */
export function rangeLabel(range: Range): string {
  if (typeof range === "string") return PRESETS[range].toLowerCase();
  const day = (date: string) => formatDate(new Date(`${date}T00:00`).getTime());
  return `${day(range.from)} to ${day(range.to)}`;
}

type RangePickerProps = {
  value: Range;
  onChange: (range: Range) => void;
  /** Leaves out the span cut into hours, for reports that have whole days only. */
  daysOnly?: boolean;
};

export function RangePicker({ value, onChange, daysOnly }: RangePickerProps) {
  const choose = (choice: string) => {
    if (choice !== "custom") return onChange(choice as keyof typeof PRESETS);
    const { from } = resolveRange("7d", Date.now());
    onChange({ from: dateInput.format(from), to: dateInput.format(Date.now()) });
  };
  return (
    <>
      {typeof value !== "string" && <CustomDates initial={value} onChange={onChange} />}
      <Select value={typeof value === "string" ? value : "custom"} onValueChange={choose}>
        <SelectTrigger aria-label="Range">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {Object.entries(PRESETS)
            .filter(([preset]) => !daysOnly || preset !== "24h")
            .map(([preset, label]) => (
              <SelectItem key={preset} value={preset}>
                {label}
              </SelectItem>
            ))}
          <SelectItem value="custom">Custom range</SelectItem>
        </SelectContent>
      </Select>
    </>
  );
}

/** The days there can be records of: today and the longest retention before it. */
const selectable = () => ({
  min: dateInput.format(midnight(new Date(), -3650)),
  max: dateInput.format(Date.now()),
});

/**
 * Keeps what is typed until both dates make a range. A date input reports a value after every
 * digit of the year, from year 2 on.
 */
function CustomDates({
  initial,
  onChange,
}: {
  initial: { from: string; to: string };
  onChange: RangePickerProps["onChange"];
}) {
  const [draft, setDraft] = useState(initial);
  const days = selectable();
  const reversed = draft.from !== "" && draft.to !== "" && draft.from > draft.to;
  const edit = (change: Partial<typeof draft>) => {
    const next = { ...draft, ...change };
    setDraft(next);
    const { min, max } = selectable();
    if (min <= next.from && next.from <= next.to && next.to <= max) onChange(next);
  };
  return (
    <>
      {reversed && (
        <span role="alert" className="text-label text-danger">
          The start is after the end
        </span>
      )}
      {(["from", "to"] as const).map((end) => (
        <Input
          key={end}
          type="date"
          aria-label={end === "from" ? "From" : "To"}
          aria-invalid={reversed || draft[end] < days.min || draft[end] > days.max}
          className="w-36"
          {...days}
          value={draft[end]}
          onChange={(event) => edit({ [end]: event.target.value })}
        />
      ))}
    </>
  );
}
