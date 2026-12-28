import { Page } from "@gatekeeper/shared/components/page";

import { PublicAddress } from "./settings/PublicAddress";
import { Retention } from "./settings/Retention";

export function Settings() {
  return (
    <Page title="Settings">
      <div className="grid items-start gap-5 xl:grid-cols-2">
        <PublicAddress />
        <Retention />
      </div>
    </Page>
  );
}
