import type { UsageGroup } from "@gatekeeper/shared/api";
import { Page } from "@gatekeeper/shared/components/page";

import { UsageView } from "../../charts/UsageView";

const GROUPS: Record<UsageGroup, string> = { user: "User", model: "Model", provider: "Provider" };

export function Usage() {
  return (
    <UsageView groups={GROUPS}>
      {(choices, report) => (
        <Page title="Usage" actions={choices}>
          {report}
        </Page>
      )}
    </UsageView>
  );
}
