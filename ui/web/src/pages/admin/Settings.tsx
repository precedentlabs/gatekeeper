import { Page } from "@gatekeeper/shared/components/page";
import { useContext } from "react";

import { ScopeContext } from "../../api/scope";
import { PublicAddress } from "./settings/PublicAddress";
import { Retention } from "./settings/Retention";

export function Settings() {
  const isOfService = useContext(ScopeContext) === "service/";
  return (
    <Page title="Settings">
      <div className="grid items-start gap-5 xl:grid-cols-2">
        {isOfService && <PublicAddress />}
        <Retention />
      </div>
    </Page>
  );
}
