import type { Qos } from "@gatekeeper/shared/api";
import { Field } from "@gatekeeper/shared/components/field";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";

import { QOS_NAMES } from "./describe";

type PriorityFieldProps = { className: string } & (
  | {
      /** The class may inherit from the level above: then `null` is "Inherit". */
      inherit: true;
      value: Qos | null;
      onChange: (value: Qos | null) => void;
    }
  | { inherit: false; value: Qos; onChange: (value: Qos) => void }
);

export function PriorityField({ className, inherit, value, onChange }: PriorityFieldProps) {
  return (
    <Field label="Priority class" help="Who goes first when all endpoints are full.">
      {(control) => (
        <Select
          value={value ?? "inherit"}
          onValueChange={(next: Qos | "inherit") => {
            if (next !== "inherit") onChange(next);
            else if (inherit) onChange(null);
          }}
        >
          <SelectTrigger {...control} className={className}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {inherit && <SelectItem value="inherit">Inherit</SelectItem>}
            {Object.entries(QOS_NAMES).map(([qos, label]) => (
              <SelectItem key={qos} value={qos}>
                {label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
    </Field>
  );
}
