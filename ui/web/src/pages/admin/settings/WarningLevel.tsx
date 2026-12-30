import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { toast } from "@gatekeeper/shared/components/toast";
import { useState } from "react";

import { Loaded } from "../../../api/Loaded";
import { useSaveSettings, useTenantSettings } from "../../../api/settings";
import { isWholeNumber, WholeNumberField } from "../../../limits/WholeNumberField";

const MIN = 1;
const MAX = 99;

function LevelForm({ stored }: { stored: number }) {
  const [input, setInput] = useState(String(stored));
  const save = useSaveSettings();
  const value = Number(input);
  const ok = isWholeNumber(input, MIN, MAX);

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
      <WholeNumberField
        label="Warning level, percent"
        help="Users are warned once this much of a policy's monthly limit is used."
        min={MIN}
        max={MAX}
        value={input}
        // What is typed during a save would be lost with the reset.
        readOnly={save.isPending}
        onChange={setInput}
      />
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" variant="primary" disabled={!ok || value === stored || save.isPending}>
          Save
        </Button>
        <span className="text-label text-muted">Changes are written to the audit log.</span>
      </div>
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
