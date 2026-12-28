import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { type ComponentProps, memo } from "react";

export const browserTimezone = () => Intl.DateTimeFormat().resolvedOptions().timeZone;

type TimezoneSelectProps = Omit<ComponentProps<typeof SelectTrigger>, "value" | "onChange"> & {
  value: string;
  onChange: (timezone: string) => void;
};

/** Has hundreds of items, also while closed; a stable `onChange` keeps them from being redrawn. */
export const TimezoneSelect = memo(function TimezoneSelect({
  value,
  onChange,
  ...trigger
}: TimezoneSelectProps) {
  // The browser's list leaves out UTC and other names the server knows.
  const zones = [...new Set(["UTC", value, ...Intl.supportedValuesOf("timeZone")])];
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger {...trigger}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent className="max-h-80">
        {zones.map((zone) => (
          <SelectItem key={zone} value={zone}>
            {zone}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
});
