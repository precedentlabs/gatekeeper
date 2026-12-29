import { ShieldCheck } from "lucide-react";
import type { ReactNode } from "react";

/** What the connection trusts, for the user to compare with what the admin says. */
export function ServerIdentity({ fingerprint, children }: { fingerprint: string; children?: ReactNode }) {
  return (
    <div className="flex gap-2.5 rounded-lg border bg-inset px-3 py-2.5">
      <ShieldCheck className="mt-px size-4 text-muted" />
      <div className="flex min-w-0 flex-col gap-1.5">
        {children}
        <div>
          <p className="text-label text-muted">Fingerprint of the server&rsquo;s key</p>
          <p className="font-mono text-micro break-all">{fingerprint}</p>
        </div>
      </div>
    </div>
  );
}
