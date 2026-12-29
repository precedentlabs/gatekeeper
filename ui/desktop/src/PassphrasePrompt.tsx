import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { useState } from "react";

import { backend, type Profile } from "./backend";
import { PassphraseField, RememberBox, warnUnlessStored } from "./Passphrase";

export function PassphrasePrompt({ profile, onClose }: { profile: Profile; onClose: () => void }) {
  const [passphrase, setPassphrase] = useState("");
  const [remember, setRemember] = useState(false);
  return (
    <FormDialog
      title={`Unlock ${profile.name}`}
      description={
        profile.is_admin
          ? "GateKeeper asks for the passphrase of an admin connection each time."
          : "The key of this connection is protected by a passphrase."
      }
      action="Connect"
      onSubmit={async () =>
        warnUnlessStored(await backend.connect(profile.id, passphrase, remember))
      }
      onClose={onClose}
    >
      <PassphraseField
        label="Passphrase"
        required
        autoFocus
        value={passphrase}
        onChange={setPassphrase}
      />
      {!profile.is_admin && <RememberBox checked={remember} onChange={setRemember} />}
    </FormDialog>
  );
}
