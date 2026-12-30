import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { toast } from "@gatekeeper/shared/components/toast";
import { useState } from "react";

import { Loaded } from "../../../api/Loaded";
import { useSaveSettings, useTenantSettings } from "../../../api/settings";
import { isWarningLevel, WarningLevelField } from "../../../limits/WarningLevelField";
import { SaveRow } from "./SaveRow";

function LevelForm({ stored }: { stored: number }) {
  const [input, setInput] = useState(String(stored));
  const save = useSaveSettings();
  const value = Number(input);

  // Awaited rather than a `mutate` callback: the refetch remounts this form before it would run.
  async function submit() {
    try {
      await save.mutateAsync({ warn_percent: value });
      toast.success("Warning level saved");
    } catch (error) {
      toast.error((error as Error).message);
    }
  }

  return (
    <form
      noValidate
      className="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <WarningLevelField
        help="Users are warned once this much of a policy's monthly limit is used."
        value={input}
        // What is typed during a save would be lost with the reset.
        readOnly={save.isPending}
        onChange={setInput}
      />
      <SaveRow disabled={!isWarningLevel(input) || value === stored || save.isPending} />
    </form>
  );
}

/** Of a tenant; the service has no policies. */
export function WarningLevel() {
  // The same query as the retention's, of which this is another part.
  const settings = useTenantSettings();
  return (
    <Card>
      <CardHeader title="Warning level" />
      <Loaded query={settings}>
        {/* A saved level resets the field; a save of another card leaves it alone. */}
        {({ warn_percent }) => <LevelForm key={warn_percent} stored={warn_percent} />}
      </Loaded>
    </Card>
  );
}
