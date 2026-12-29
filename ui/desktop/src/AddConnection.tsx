import { Badge } from "@gatekeeper/shared/components/badge";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { useRef, useState } from "react";

import { backend, CommandError, type InvitePreview } from "./backend";
import { LocalAddressFields, useLocalAddress } from "./LocalAddress";
import { PassphraseField, RememberBox, warnUnlessStored } from "./Passphrase";
import { ServerIdentity } from "./ServerIdentity";

type AddConnectionProps = { onSaved: () => Promise<unknown>; onClose: () => void };

export function AddConnection({ onSaved, onClose }: AddConnectionProps) {
  const [text, setText] = useState("");
  const [invite, setInvite] = useState<InvitePreview>();
  const [inviteError, setInviteError] = useState<string>();
  const latest = useRef("");
  const [name, setName] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [repeated, setRepeated] = useState("");
  const [remember, setRemember] = useState(false);
  const address = useLocalAddress({ bind_addr: "", bind_port: 0 });
  const canRemember = invite?.is_admin === false && passphrase !== "";

  async function read(next: string) {
    setText(next);
    setInvite(undefined);
    setInviteError(undefined);
    latest.current = next;
    if (next.trim() === "") return;
    try {
      const preview = await backend.previewInvite(next);
      if (latest.current !== next) return;
      setInvite(preview);
      // As the command line names them, so that the two of one server differ.
      setName(preview.is_admin ? `${preview.server_host}-admin` : preview.server_host);
      address.setAddr(preview.bind_addr);
      address.setPort(String(preview.bind_port));
    } catch (reason) {
      if (latest.current === next) setInviteError((reason as Error).message);
    }
  }

  async function submit() {
    if (!invite) {
      const isReading = inviteError === undefined && text.trim() !== "";
      throw new Error(isReading ? "Wait until the invite is read." : "Paste a valid invite first.");
    }
    if (passphrase !== repeated) throw new Error("The two passphrases are different.");
    try {
      const isStored = await address.submit(() =>
        backend.join({
          ...address.fields,
          invite: text,
          name,
          passphrase: passphrase || null,
          remember: canRemember && remember,
        }),
      );
      warnUnlessStored(isStored);
    } catch (reason) {
      if (!(reason instanceof CommandError && reason.kind === "host_key_mismatch")) throw reason;
      throw new Error(
        `Security warning: ${reason.message} Someone may be impersonating it, so the invite was not used. Ask your admin before you try again.`,
      );
    }
    await onSaved();
  }

  return (
    <FormDialog
      title="Add connection"
      description="Paste the invite from your GateKeeper admin. It works once."
      action="Join and connect"
      className="max-w-140"
      onSubmit={submit}
      onClose={onClose}
    >
      <Field label="Invite" error={inviteError}>
        {(control) => (
          <Input
            {...control}
            required
            autoFocus
            autoComplete="off"
            spellCheck={false}
            placeholder="gk1_…"
            className="font-mono text-label"
            value={text}
            onChange={(event) => void read(event.target.value)}
          />
        )}
      </Field>
      {invite && (
        <>
          <ServerIdentity fingerprint={invite.host_fingerprint}>
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-0.5 [&_dt]:text-muted">
              <dt>Server</dt>
              <dd className="break-all">
                {invite.server_host}:{invite.server_port}
              </dd>
              <dt>User name</dt>
              <dd className="flex items-center gap-2">
                {invite.username}
                {invite.is_admin && <Badge>admin</Badge>}
              </dd>
            </dl>
          </ServerIdentity>
          <Field label="Name" help="What this connection is called on this computer.">
            {(control) => (
              <Input
                {...control}
                required
                value={name}
                onChange={(event) => setName(event.target.value)}
              />
            )}
          </Field>
          <div className="grid grid-cols-2 gap-4">
            <PassphraseField
              label={invite.is_admin ? "New passphrase" : "New passphrase (optional)"}
              help={
                invite.is_admin
                  ? "Protects the admin key. It is asked each time you connect."
                  : "Protects the key file on this computer."
              }
              required={invite.is_admin}
              value={passphrase}
              onChange={setPassphrase}
            />
            <PassphraseField
              label="Repeat the passphrase"
              required={passphrase !== ""}
              value={repeated}
              onChange={setRepeated}
            />
          </div>
          {canRemember && <RememberBox checked={remember} onChange={setRemember} />}
          <LocalAddressFields address={address} />
        </>
      )}
    </FormDialog>
  );
}
