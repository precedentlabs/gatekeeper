import { Page } from "@gatekeeper/shared/components/page";

import { Log } from "./security/Log";
import { Retention } from "./security/Retention";
import { Warnings } from "./security/Warnings";

export function Security() {
  return (
    <Page title="Security">
      <div className="grid items-start gap-5 xl:grid-cols-[minmax(0,1fr)_320px]">
        <Warnings />
        <Retention />
      </div>
      <Log />
    </Page>
  );
}
