import { Switch } from "@gatekeeper/shared/components/switch";
import { toast } from "@gatekeeper/shared/components/toast";
import { useEffect, useState } from "react";

import { backend } from "./backend";

export function StartOnLogin() {
  /** Missing until the system has answered. */
  const [enabled, setEnabled] = useState<boolean>();

  useEffect(() => {
    backend.startsOnLogin().then(setEnabled, () => {
      toast.error("The system did not say whether GateKeeper starts on login.");
    });
  }, []);

  async function change(next: boolean) {
    setEnabled(next);
    try {
      await backend.setStartsOnLogin(next);
    } catch {
      setEnabled(!next);
      toast.error("The system did not accept the change.");
    }
  }

  return (
    <footer className="border-t bg-sidebar px-6 py-3 max-sm:px-4">
      <label className="mx-auto flex max-w-168 cursor-pointer items-center gap-2.5">
        <Switch
          checked={enabled ?? false}
          disabled={enabled === undefined}
          onCheckedChange={(next) => void change(next)}
        />
        Start GateKeeper in the tray when you log in
      </label>
    </footer>
  );
}
