import { Button } from "@gatekeeper/shared/components/button";
import type { ReactNode } from "react";

/** The end of a settings form: "Save", further buttons and where the change is recorded. */
export const SaveRow = ({ disabled, children }: { disabled: boolean; children?: ReactNode }) => (
  <div className="flex flex-wrap items-center gap-3">
    <Button type="submit" variant="primary" disabled={disabled}>
      Save
    </Button>
    {children}
    <span className="text-label text-muted">Changes are written to the audit log.</span>
  </div>
);
