import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import { Page } from "@gatekeeper/shared/components/page";

import { snippets } from "./snippets";

export function Connect() {
  return (
    <Page title="Connect">
      <p className="max-w-[72ch] text-muted">
        Point your client at this address while the tunnel is connected. The key{" "}
        <code className="font-mono">gatekeeper</code> is a dummy value that is ignored: your SSH key,
        used by the tunnel, identifies you. In PowerShell, write{" "}
        <code className="font-mono">$env:NAME = "value"</code> instead of{" "}
        <code className="font-mono">export NAME=value</code>.
      </p>
      {snippets(window.location.origin).map(({ title, place, note, code }) => (
        <Card key={title}>
          <CardHeader title={title} qualifier={place}>
            <CopyButton text={code} label={`Copy ${title} settings`} />
          </CardHeader>
          {note && <p className="mb-2.5 text-muted">{note}</p>}
          <pre className="overflow-x-auto rounded-md border bg-inset px-3 py-2.5 font-mono text-label">
            {code}
          </pre>
        </Card>
      ))}
    </Page>
  );
}
