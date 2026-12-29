import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { toast } from "@gatekeeper/shared/components/toast";
import type { ComponentProps, ReactNode } from "react";

type PassphraseFieldProps = Omit<ComponentProps<typeof Input>, "type" | "value" | "onChange"> & {
  label: string;
  help?: ReactNode;
  value: string;
  onChange: (value: string) => void;
};

export function PassphraseField({ label, help, onChange, ...input }: PassphraseFieldProps) {
  return (
    <Field label={label} help={help}>
      {(control) => (
        <Input
          {...control}
          {...input}
          type="password"
          autoComplete="off"
          onChange={(event) => onChange(event.target.value)}
        />
      )}
    </Field>
  );
}

type RememberBoxProps = { checked: boolean; onChange: (checked: boolean) => void };

export function RememberBox({ checked, onChange }: RememberBoxProps) {
  return (
    <label className="flex cursor-pointer items-center gap-2">
      <Checkbox checked={checked} onCheckedChange={(checked) => onChange(checked === true)} />
      Remember it in the system&rsquo;s keychain
    </label>
  );
}

export function warnUnlessStored(isStored: boolean) {
  if (isStored) return;
  toast.warning("The passphrase was not remembered", {
    description: "The system's keychain is not available. GateKeeper asks each time you connect.",
  });
}
