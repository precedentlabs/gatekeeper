import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { Switch } from "@gatekeeper/shared/components/switch";
import { useEffect, useState } from "react";

import { backend, type PassphraseChange, type PassphraseStorage, type Profile } from "./backend";
import { LocalAddressFields, useLocalAddress } from "./LocalAddress";
import { PassphraseField } from "./Passphrase";
import { ServerIdentity } from "./ServerIdentity";

type EditConnectionProps = {
  profile: Profile;
  onSaved: () => Promise<unknown>;
  onClose: () => void;
};

export function EditConnection({ profile, onSaved, onClose }: EditConnectionProps) {
  const [form, setForm] = useState({
    name: profile.name,
    server_host: profile.server_host,
    server_port: String(profile.server_port),
    username: profile.username,
    key_path: profile.key_path,
  });
  const address = useLocalAddress(profile);
  const [connectOnStart, setConnectOnStart] = useState(profile.connect_on_start);
  /** Missing until it is known, and for an admin connection, which never remembers. */
  const [storage, setStorage] = useState<PassphraseStorage>();
  const [remember, setRemember] = useState(false);
  const [passphrase, setPassphrase] = useState("");

  useEffect(() => {
    if (profile.is_admin) return;
    backend.passphraseStorage(profile.id).then(
      (storage) => {
        setStorage(storage);
        setRemember(storage === "remembered");
      },
      // An unusable key file, which saving reports.
      () => {},
    );
  }, [profile]);

  const text = (field: keyof typeof form) => ({
    required: true,
    spellCheck: false,
    value: form[field],
    onChange: (event: { target: { value: string } }) =>
      setForm({ ...form, [field]: event.target.value }),
  });

  function passphraseChange(): PassphraseChange {
    if (remember && storage === "asked") return { action: "remember", passphrase };
    return { action: !remember && storage === "remembered" ? "forget" : "keep" };
  }

  async function submit() {
    const edit = {
      ...form,
      ...address.fields,
      id: profile.id,
      server_port: Number(form.server_port),
      connect_on_start: connectOnStart,
    };
    await address.submit(() => backend.saveProfile(edit, passphraseChange()));
    await onSaved();
  }

  return (
    <FormDialog
      title={`Edit ${profile.name}`}
      action="Save"
      className="max-w-140"
      onSubmit={submit}
      onClose={onClose}
    >
      <Field label="Name">{(control) => <Input {...control} {...text("name")} />}</Field>
      <div className="grid grid-cols-[1fr_120px] gap-4">
        <Field label="Server address">
          {(control) => <Input {...control} {...text("server_host")} />}
        </Field>
        <Field label="Server port">
          {(control) => (
            <Input {...control} type="number" min={1} max={65535} {...text("server_port")} />
          )}
        </Field>
      </div>
      <ServerIdentity fingerprint={profile.host_fingerprint} />
      <div className="grid grid-cols-2 gap-4">
        <Field label="User name">
          {(control) => <Input {...control} {...text("username")} />}
        </Field>
        <Field label="Key file">
          {(control) => <Input {...control} title={form.key_path} {...text("key_path")} />}
        </Field>
      </div>
      <LocalAddressFields address={address} />
      <div className="flex flex-col gap-3">
        <label className="flex cursor-pointer items-center gap-2.5">
          <Switch checked={connectOnStart} onCheckedChange={setConnectOnStart} />
          Connect when GateKeeper starts
        </label>
        {(storage === "asked" || storage === "remembered") && (
          <label className="flex cursor-pointer items-center gap-2.5">
            <Switch checked={remember} onCheckedChange={setRemember} />
            Remember the passphrase in the system&rsquo;s keychain
          </label>
        )}
        {storage === "asked" && remember && (
          <PassphraseField
            label="Passphrase of the key"
            required
            value={passphrase}
            onChange={setPassphrase}
          />
        )}
      </div>
    </FormDialog>
  );
}
