import { useId } from "react";

import { Checkbox } from "./checkbox";

type CheckListProps<T> = {
  legend: string;
  items: { id: T; label: string }[];
  selected: T[];
  onChange: (selected: T[]) => void;
  /** Shown when there is nothing to pick. */
  empty?: string;
  /** Shown under the items; the group is described by it. */
  help?: string;
};

/** Picks any number of items. */
export function CheckList<T extends string | number>({
  legend,
  items,
  selected,
  onChange,
  empty,
  help,
}: CheckListProps<T>) {
  const helpId = `${useId()}-help`;
  return (
    <fieldset className="min-w-0" aria-describedby={help ? helpId : undefined}>
      <legend className="mb-1.5 text-label font-medium text-muted">{legend}</legend>
      {items.length === 0 && <p className="text-label text-muted">{empty}</p>}
      <div className="flex max-h-48 flex-wrap gap-x-4 gap-y-2 overflow-y-auto">
        {items.map(({ id, label }) => (
          <label key={id} className="flex cursor-pointer items-center gap-2">
            <Checkbox
              checked={selected.includes(id)}
              onCheckedChange={(checked) =>
                onChange(checked === true ? [...selected, id] : selected.filter((s) => s !== id))
              }
            />
            {label}
          </label>
        ))}
      </div>
      {help && (
        <p id={helpId} className="mt-1.5 text-label text-muted">
          {help}
        </p>
      )}
    </fieldset>
  );
}
