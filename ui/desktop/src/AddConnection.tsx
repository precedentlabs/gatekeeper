import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { ChevronRight } from "lucide-react";
import { useRef, useState } from "react";

import { backend, CommandError, type InvitePreview, type Person } from "./backend";
import { LocalAddressFields, useLocalAddress } from "./LocalAddress";
import { PassphraseField, RememberBox, warnUnlessStored } from "./Passphrase";
import { ServerIdentity } from "./ServerIdentity";

/** The message of a command that reaches for the server; another host key is a warning. */
function explain(reason: unknown): Error {
  const error = reason as Error;
  if (!(error instanceof CommandError && error.kind === "host_key_mismatch")) return error;
  return new Error(
    `Security warning: ${error.message} Someone may be impersonating it, so the invite was not used. Ask your admin before you try again.`,
  );
}

type AddConnectionProps = { onSaved: () => Promise<unknown>; onClose: () => void };

export function AddConnection({ onSaved, onClose }: AddConnectionProps) {
  const [text, setText] = useState("");
  const [invite, setInvite] = useState<InvitePreview>();
  const [inviteError, setInviteError] = useState<string>();
  /** The number of the latest request; the answer to an earlier one is dropped. */
  const latest = useRef(0);
  const inviteField = useRef<HTMLInputElement>(null);
  const settings = useRef<HTMLDetailsElement>(null);
  /** Who takes the seat of a seat code; kept when another invite is pasted. */
  const [person, setPerson] = useState<Person>({ first_name: "", last_name: "", username: "" });
  /** A refused login name, marked while that invite and that name are in the form. */
  const [refused, setRefused] = useState<{ invite: string; username: string; message: string }>();
  const [name, setName] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [repeated, setRepeated] = useState("");
  const [remember, setRemember] = useState(false);
  const address = useLocalAddress({ bind_addr: "", bind_port: 0 });
  const needsPassphrase = invite?.is_admin === true;
  const canRemember = !needsPassphrase && passphrase !== "";
  const isSeat = invite?.username === null;
  const isRefused = refused?.invite === text && refused.username === person.username.trim();

  async function read(next: string) {
    setText(next);
    setInvite(undefined);
    setInviteError(undefined);
    const asked = ++latest.current;
    if (next.trim() === "") return;
    try {
      const preview = await backend.previewInvite(next);
      if (latest.current !== asked) return;
      setInvite(preview);
      setName(preview.name);
      address.setAddr(preview.bind_addr);
      address.setPort(String(preview.bind_port));
    } catch (reason) {
      if (latest.current === asked) setInviteError(explain(reason).message);
    }
  }

  async function submit() {
    if (!invite) {
      const isReading = inviteError === undefined && text.trim() !== "";
      throw new Error(isReading ? "Wait until the invite is read." : "Paste a valid invite first.");
    }
    if (passphrase !== repeated) {
      if (!needsPassphrase) settings.current?.setAttribute("open", "");
      throw new Error("The two passphrases are different.");
    }
    try {
      const isStored = await address.submit(() =>
        backend
          .join({
            ...address.fields,
            invite: text,
            name,
            person: isSeat ? { ...person, username: person.username.trim() } : null,
            passphrase: passphrase || null,
            remember: canRemember && remember,
          })
          .catch((reason: CommandError) => {
            // The name, the address and the port are under "More settings".
            if (reason.kind === "invalid" || reason.kind === "address_unconfirmed") {
              settings.current?.setAttribute("open", "");
            }
            throw reason;
          }),
      );
      warnUnlessStored(isStored);
    } catch (reason) {
      if (!(reason instanceof CommandError && reason.kind === "login_name")) throw explain(reason);
      setRefused({ invite: text, username: person.username.trim(), message: reason.message });
      throw new Error("Choose another login name.");
    }
    await onSaved();
  }

  const personField = (field: keyof Person) => ({
    required: true,
    autoComplete: "off",
    value: person[field],
    onChange: (event: { target: { value: string } }) =>
      setPerson({ ...person, [field]: event.target.value }),
  });

  const passphrases = (
    <>
      <div className="grid grid-cols-2 gap-4">
        <PassphraseField
          label={needsPassphrase ? "New passphrase" : "New passphrase (optional)"}
          help={
            needsPassphrase
              ? "Protects the admin key. It is asked each time you connect."
              : "Protects the key file on this computer."
          }
          required={needsPassphrase}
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
    </>
  );

  return (
    <FormDialog
      title="Add connection"
      description="Paste the invite you were sent."
      action="Join and connect"
      className="max-w-140"
      onSubmit={submit}
      onClose={onClose}
      errorFor={text}
    >
      <Field label="Invite" error={inviteError}>
        {(control) => (
          <Input
            {...control}
            ref={inviteField}
            required
            autoFocus
            autoComplete="off"
            spellCheck={false}
            placeholder="gk2_…"
            className="font-mono text-label"
            value={text}
            onChange={(event) => void read(event.target.value)}
          />
        )}
      </Field>
      {inviteError !== undefined && (
        <Button
          size="small"
          className="self-start"
          onClick={() => {
            // The button goes while the server is asked; the focus must not go with it.
            inviteField.current?.focus();
            void read(text);
          }}
        >
          Try again
        </Button>
      )}
      {inviteError === undefined && text.trim() !== "" && (
        <p role="status" className="text-title font-semibold wrap-anywhere">
          {!invite
            ? "Asking the server…"
            : invite.organization === null
              ? "You are becoming a service admin"
              : `You are joining ${invite.organization}`}
        </p>
      )}
      {invite && (
        <>
          {isSeat ? (
            <>
              <div className="grid grid-cols-2 gap-4">
                <Field label="First name">
                  {(control) => <Input {...control} {...personField("first_name")} />}
                </Field>
                <Field label="Last name">
                  {(control) => <Input {...control} {...personField("last_name")} />}
                </Field>
              </div>
              <Field
                label="Login name"
                help="For example jane.doe."
                error={isRefused ? refused.message : undefined}
              >
                {(control) => (
                  <Input
                    {...control}
                    {...personField("username")}
                    autoCapitalize="none"
                    spellCheck={false}
                  />
                )}
              </Field>
            </>
          ) : (
            <p className="flex flex-wrap items-center gap-2">
              <span className="text-muted">User name</span>
              <span className="break-all">{invite.username}</span>
              {invite.is_admin && <Badge>admin</Badge>}
            </p>
          )}
          {needsPassphrase && passphrases}
          {/* A field that the browser refuses on submit has to show, or nothing seems to happen. */}
          <details
            ref={settings}
            className="group"
            onInvalid={(event) => {
              event.currentTarget.open = true;
            }}
          >
            <summary className="flex cursor-pointer list-none items-center gap-1.5 rounded-md text-label font-medium text-muted [&::-webkit-details-marker]:hidden">
              <ChevronRight className="size-4 transition-transform group-open:rotate-90" />
              More settings
            </summary>
            <div className="mt-4 flex flex-col gap-4">
              <ServerIdentity fingerprint={invite.host_fingerprint}>
                <dl className="grid grid-cols-[auto_1fr] gap-x-4 [&_dt]:text-muted">
                  <dt>Server</dt>
                  <dd className="break-all">
                    {invite.server_host}:{invite.server_port}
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
              {!needsPassphrase && passphrases}
              <LocalAddressFields address={address} />
            </div>
          </details>
        </>
      )}
    </FormDialog>
  );
}
