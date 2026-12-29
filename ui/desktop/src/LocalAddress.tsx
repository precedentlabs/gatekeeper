import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { useState } from "react";

import { CommandError } from "./backend";
import { Notice } from "./Notice";

/** The local address of a form. The backend decides which addresses need a confirmation. */
export function useLocalAddress(initial: { bind_addr: string; bind_port: number }) {
  const [addr, setAddr] = useState(initial.bind_addr);
  const [port, setPort] = useState(String(initial.bind_port));
  const [warning, setWarning] = useState<string>();
  const [confirmed, setConfirmed] = useState(false);

  return {
    addr,
    port,
    warning,
    confirmed,
    setPort,
    setConfirmed,
    setAddr(next: string) {
      setAddr(next);
      setWarning(undefined);
      setConfirmed(false);
    },
    fields: { bind_addr: addr, bind_port: Number(port), address_confirmed: confirmed },
    /** Runs a command with `fields`; an address that needs a confirmation brings up the question. */
    async submit<T>(command: () => Promise<T>): Promise<T> {
      try {
        return await command();
      } catch (error) {
        if (!(error instanceof CommandError && error.kind === "address_unconfirmed")) throw error;
        setWarning(error.message);
        throw new Error("Confirm the local address, or use 127.0.0.1.");
      }
    },
  };
}

export function LocalAddressFields({ address }: { address: ReturnType<typeof useLocalAddress> }) {
  return (
    <>
      <div className="grid grid-cols-[1fr_120px] gap-4">
        <Field label="Local address">
          {(control) => (
            <Input
              {...control}
              required
              spellCheck={false}
              value={address.addr}
              onChange={(event) => address.setAddr(event.target.value)}
            />
          )}
        </Field>
        <Field label="Local port">
          {(control) => (
            <Input
              {...control}
              required
              type="number"
              min={1}
              max={65535}
              value={address.port}
              onChange={(event) => address.setPort(event.target.value)}
            />
          )}
        </Field>
      </div>
      {address.warning !== undefined && (
        <Notice tone="warning" title={address.warning}>
          <label className="flex cursor-pointer items-center gap-2">
            <Checkbox
              checked={address.confirmed}
              onCheckedChange={(checked) => address.setConfirmed(checked === true)}
            />
            Use {address.addr} anyway
          </label>
        </Notice>
      )}
    </>
  );
}
