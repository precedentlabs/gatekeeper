import type { ServiceSettings } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { toast } from "@gatekeeper/shared/components/toast";
import { useState } from "react";

import type { ApiError } from "../../../api/client";
import { Loaded } from "../../../api/Loaded";
import { useSaveSettings, useServiceSettings } from "../../../api/settings";

function AddressForm({ stored }: { stored: ServiceSettings }) {
  const effective = stored.public_address ?? stored.config_public_address;
  const fromConfig = stored.public_address === null;
  const [input, setInput] = useState(effective);
  const save = useSaveSettings();
  const address = input.trim();
  // The server checks the shape of an address; its refusal belongs to the field.
  const refused = save.error?.status === 400 ? save.error.message : undefined;

  // Awaited rather than a `mutate` callback: the refetch remounts this form before it would run.
  async function apply(public_address: string | null) {
    try {
      await save.mutateAsync({ public_address });
      toast.success("Public address saved");
    } catch (error) {
      // What a save throws.
      const { status, message } = error as ApiError;
      if (status !== 400) toast.error(message);
    }
  }

  return (
    <form
      noValidate
      className="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        void apply(address);
      }}
    >
      <div>
        <p className="flex flex-wrap items-center gap-2">
          <span className="font-mono text-title font-semibold break-all">{effective}</span>
          <Badge>{fromConfig ? "From the config file" : "Set here"}</Badge>
        </p>
        {!fromConfig && (
          <p className="text-label text-muted">
            The config file says{" "}
            <span className="font-mono break-all">{stored.config_public_address}</span>.
          </p>
        )}
      </div>
      <Field
        label="New address"
        help="Host and port that clients reach, such as gate.example.com:2222."
        error={refused}
      >
        {(control) => (
          <Input
            {...control}
            className="max-w-sm font-mono"
            autoComplete="off"
            spellCheck={false}
            // The saved address resets the field, which would drop what was typed meanwhile.
            readOnly={save.isPending}
            value={input}
            onChange={(event) => {
              setInput(event.target.value);
              if (save.isError) save.reset();
            }}
          />
        )}
      </Field>
      <p className="max-w-[72ch] text-label text-muted">
        Invites created from now on carry this address. Existing invites and connections already set
        up keep the old address; users change it in their client.
      </p>
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" variant="primary" disabled={address === effective || save.isPending}>
          Save
        </Button>
        <Button disabled={fromConfig || save.isPending} onClick={() => void apply(null)}>
          Use the config file's value
        </Button>
        <span className="text-label text-muted">Changes are written to the audit log.</span>
      </div>
    </form>
  );
}

export function PublicAddress() {
  const settings = useServiceSettings();
  return (
    <Card>
      <CardHeader title="Public address" />
      <Loaded query={settings}>
        {(stored) => (
          // A saved address resets the field; a save of the other card leaves it alone.
          <AddressForm
            key={`${stored.public_address} ${stored.config_public_address}`}
            stored={stored}
          />
        )}
      </Loaded>
    </Card>
  );
}
