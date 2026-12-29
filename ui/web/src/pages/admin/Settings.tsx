import { Page } from "@gatekeeper/shared/components/page";

import { useIsService } from "../../api/scope";
import { PublicAddress } from "./settings/PublicAddress";
import { Retention } from "./settings/Retention";

export function Settings() {
  const isOfService = useIsService();
  return (
    <Page title="Settings">
      <div className="grid items-start gap-5 xl:grid-cols-2">
        {isOfService && <PublicAddress />}
        <Retention />
      </div>
    </Page>
  );
}
