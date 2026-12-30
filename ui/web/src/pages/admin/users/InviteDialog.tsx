import type { InviteCreated } from "@gatekeeper/shared/api";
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
import { type ReactNode, useEffect, useRef } from "react";

import { useCreateInvite } from "../../../api/users";

/** The dialog around a text that is shown only once: an invite or a seat code. */
export function InviteTextDialog({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      {/* A stray click must not throw away a text that is shown only once. */}
      <DialogContent onInteractOutside={(event) => event.preventDefault()}>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>
          Send it to them: they paste it into the desktop app or run <code>gatekeeper join</code>{" "}
          with it. It is shown only now.
        </DialogDescription>
        {children}
        <DialogFooter>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** The text to send, with Copy; `uses` says for how many it works. */
export function InviteText({ invite, uses }: { invite: InviteCreated; uses: string }) {
  return (
    <>
      <div className="flex items-start gap-2 rounded-md border bg-inset p-2.5">
        <code className="min-w-0 flex-1 font-mono text-label break-all select-all">
          {invite.invite}
        </code>
        <CopyButton text={invite.invite} label="Copy invite" />
      </div>
      <p className="text-label text-muted">
        {uses}, until {formatDateTime(invite.expires_at)}.
      </p>
    </>
  );
}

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
    <InviteTextDialog title={`Invite for ${user.username}`} onClose={onClose}>
      {isAdmin && (
        <p className="flex items-center gap-2 text-label text-muted">
          <Badge tone="warning">admin invite</Badge>
          The new key can manage GateKeeper and needs a passphrase.
        </p>
      )}
      {create.data ? (
        <InviteText invite={create.data} uses="Works once" />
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
    </InviteTextDialog>
  );
}
