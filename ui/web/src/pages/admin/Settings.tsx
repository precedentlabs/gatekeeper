import { Page } from "@gatekeeper/shared/components/page";

import { useIsService } from "../../api/scope";
import { PublicAddress } from "./settings/PublicAddress";
import { Retention } from "./settings/Retention";
import { WarningLevel } from "./settings/WarningLevel";

export function Settings() {
  const isOfService = useIsService();
  return (
    <Page title="Settings">
      <div className="grid items-start gap-5 xl:grid-cols-2">
        {isOfService && <PublicAddress />}
        <Retention />
        {!isOfService && <WarningLevel />}
      </div>
      {!isOfService && (
        <p className="max-w-[72ch] text-muted">
          Service admins have full access to this organization. What they do is in the audit log.
        </p>
      )}
    </Page>
  );
}
