import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@gatekeeper/shared/components/dialog";
import { formatDateTime } from "@gatekeeper/shared/format";
import { useEffect, useRef } from "react";

import { useCreateInvite } from "../../../api/users";

type InviteDialogProps = {
  user: { id: number; username: string };
  isAdmin: boolean;
  onClose: () => void;
};

/** Creates an invite when it opens and shows it; the text cannot be fetched again. */
export function InviteDialog({ user, isAdmin, onClose }: InviteDialogProps) {
  const create = useCreateInvite(user.id);
  const started = useRef(false);
  const send = () => create.mutate({ is_admin: isAdmin });
  useEffect(() => {
    // Once, although strict mode runs effects twice: every call makes another invite.
    if (started.current) return;
    started.current = true;
    send();
  });

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      {/* A stray click must not throw away a text that is shown only once. */}
      <DialogContent onInteractOutside={(event) => event.preventDefault()}>
        <DialogTitle>Invite for {user.username}</DialogTitle>
        <DialogDescription>
          Send it to them: they paste it into the desktop app or run <code>gatekeeper join</code>{" "}
          with it. It is shown only now.
        </DialogDescription>
        {isAdmin && (
          <p className="flex items-center gap-2 text-label text-muted">
            <Badge tone="warning">admin invite</Badge>
            The new key can manage GateKeeper and needs a passphrase.
          </p>
        )}
        {create.data ? (
          <>
            <div className="flex items-start gap-2 rounded-md border bg-inset p-2.5">
              <code className="min-w-0 flex-1 font-mono text-label break-all select-all">
                {create.data.invite}
              </code>
              <CopyButton text={create.data.invite} label="Copy invite" />
            </div>
            <p className="text-label text-muted">
              Works once, until {formatDateTime(create.data.expires_at)}.
            </p>
          </>
        ) : create.error ? (
          <div className="flex items-center gap-3">
            <p role="alert" className="text-danger">
              {create.error.message}
            </p>
            <Button size="small" className="ml-auto" onClick={send}>
              Try again
            </Button>
          </div>
        ) : (
          <p role="status" className="text-muted">
            Creating the invite
          </p>
        )}
        <DialogFooter>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
