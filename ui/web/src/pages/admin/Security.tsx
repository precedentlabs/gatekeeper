import { Page } from "@gatekeeper/shared/components/page";
import { formatCount } from "@gatekeeper/shared/format";
import { useContext } from "react";
import { Link } from "react-router";

import { ScopeContext } from "../../api/scope";
import { useSettings } from "../../api/settings";
import { Log } from "./security/Log";
import { Warnings } from "./security/Warnings";

/** How far back the log reaches; the periods are set on the Settings page. */
function CurrentRetention() {
  const { data, error } = useSettings();
  const base = useContext(ScopeContext);
  return (
    <p className="text-muted">
      {data
        ? `Kept for: audit log ${formatCount(data.audit_retention_days)} days, request records ${formatCount(data.usage_retention_days)} days.`
        : error
          ? `The retention periods could not be read: ${error.message}`
          : "Reading the retention periods…"}{" "}
      <Link to={`/${base}settings`} className="text-accent hover:underline">
        Change in Settings
      </Link>
    </p>
  );
}

export function Security() {
  return (
    <Page title="Security">
      <Warnings />
      <CurrentRetention />
      <Log />
    </Page>
  );
}
