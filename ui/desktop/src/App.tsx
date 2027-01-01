import { Button } from "@gatekeeper/shared/components/button";
import { ConfirmDialog } from "@gatekeeper/shared/components/confirm-dialog";
import { Page } from "@gatekeeper/shared/components/page";
import { toast } from "@gatekeeper/shared/components/toast";
import { ArrowUp, KeyRound, Plus } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";

import { AddConnection } from "./AddConnection";
import { backend, type Profile } from "./backend";
import { ConnectionCard } from "./ConnectionCard";
import { isActive, useConnections } from "./connections";
import { EditConnection } from "./EditConnection";
import { Notice } from "./Notice";
import { PassphrasePrompt } from "./PassphrasePrompt";
import { StartOnLogin } from "./StartOnLogin";
import { UpdateDialog } from "./UpdateDialog";
import { pillVersion, useUpdater } from "./updater";

type Open = { kind: "add" } | { kind: "edit" | "delete"; profile: Profile } | { kind: "update" };

function Empty({ children }: { children: ReactNode }) {
  return (
    <section className="flex flex-col items-center gap-3 rounded-xl border border-dashed border-hairline-strong px-6 py-14 text-center">
      <span className="flex size-10 items-center justify-center rounded-lg bg-accent/12 text-accent">
        <KeyRound className="size-5" />
      </span>
      <h2 className="text-title font-semibold">No connections yet</h2>
      <p className="max-w-[44ch] text-muted">
        Ask your GateKeeper admin for an invite. It holds the server&rsquo;s address and registers
        this computer once.
      </p>
      {children}
    </section>
  );
}

export function App() {
  const { connections, error, reload, prompt, closePrompt } = useConnections();
  const updater = useUpdater();
  const { check } = updater;
  const [open, setOpen] = useState<Open>();
  const close = () => setOpen(undefined);
  const add = () => setOpen({ kind: "add" });

  const pill = pillVersion(updater.snapshot);
  const activeConnections = connections?.filter((c) => isActive(c.status)).length ?? 0;
  const dialogOpen = open !== undefined && (open.kind !== "update" || updater.snapshot !== undefined);
  const openUpdates = (shouldCheck: boolean) => {
    setOpen({ kind: "update" });
    if (shouldCheck) void check();
  };

  useEffect(() => {
    let isMounted = true;
    let stop: (() => void) | undefined;
    void backend
      .onOpenUpdateDialog(({ check: shouldCheck }) => isMounted && openUpdates(shouldCheck))
      .then((unlisten) => (isMounted ? (stop = unlisten) : unlisten()));
    return () => {
      isMounted = false;
      stop?.();
    };
  }, [check]);

  return (
    <div className="flex min-h-dvh flex-col">
      <main className="mx-auto w-full max-w-180 flex-1 px-6 py-5 max-sm:px-4">
        <Page
          title="Connections"
          actions={
            connections !== undefined &&
            connections.length > 0 && (
              <Button onClick={add}>
                <Plus />
                Add connection
              </Button>
            )
          }
        >
          {error !== undefined && (
            <Notice
              tone="danger"
              title="The saved connections could not be read"
              action={
                <Button size="small" onClick={() => void reload()}>
                  Try again
                </Button>
              }
            >
              <p className="break-words">{error}</p>
            </Notice>
          )}
          {connections?.length === 0 && (
            <Empty>
              <Button variant="primary" className="mt-1" onClick={add}>
                <Plus />
                Add connection
              </Button>
            </Empty>
          )}
          {connections !== undefined && connections.length > 0 && (
            <ul aria-label="Connections" className="flex flex-col gap-3">
              {connections.map((connection) => (
                <li key={connection.profile.id}>
                  <ConnectionCard
                    connection={connection}
                    onEdit={() => setOpen({ kind: "edit", profile: connection.profile })}
                    onDelete={() => setOpen({ kind: "delete", profile: connection.profile })}
                  />
                </li>
              ))}
            </ul>
          )}
        </Page>
      </main>
      <footer className="border-t bg-sidebar px-6 py-3 max-sm:px-4">
        <div className="mx-auto flex max-w-168 flex-wrap items-center justify-between gap-3">
          <StartOnLogin />
          {updater.snapshot && (
            <div className="flex items-center gap-2">
              {pill !== null && (
                <Button
                  size="small"
                  variant="default"
                  className="border-accent/40 text-accent"
                  aria-label={`Update available: v${pill}`}
                  onClick={() => setOpen({ kind: "update" })}
                >
                  <ArrowUp />
                  v{pill}
                </Button>
              )}
              <Button
                size="small"
                variant="ghost"
                className="font-mono"
                title="Check for updates"
                onClick={() => openUpdates(true)}
              >
                v{updater.snapshot.current_version}
              </Button>
            </div>
          )}
        </div>
      </footer>

      {open?.kind === "add" && <AddConnection onSaved={reload} onClose={close} />}
      {open?.kind === "edit" && (
        <EditConnection profile={open.profile} onSaved={reload} onClose={close} />
      )}
      {open?.kind === "delete" && (
        <ConfirmDialog
          open
          onOpenChange={close}
          title={`Delete ${open.profile.name}?`}
          description="This removes the connection and its key from this computer. You need a new invite to connect again. An admin can remove the key from the server as well."
          action="Delete connection"
          onConfirm={async () => {
            // A toast, and the list read again: the connection is gone even when its key file
            // cannot be removed.
            await backend
              .deleteProfile(open.profile.id)
              .catch((error: Error) => toast.error(error.message));
            await reload();
          }}
        />
      )}
      {open?.kind === "update" && updater.snapshot && (
        <UpdateDialog
          snapshot={updater.snapshot}
          progress={updater.progress}
          activeConnections={activeConnections}
          onClose={close}
          onCheck={updater.check}
          onInstall={updater.install}
          onSkip={updater.skip}
          onClearSkipped={updater.clearSkipped}
          onSetAutoCheck={updater.setAutoCheck}
          onOpenReleasePage={updater.openReleasePage}
        />
      )}
      {!dialogOpen && prompt && (
        <PassphrasePrompt key={prompt.profile.id} profile={prompt.profile} onClose={closePrompt} />
      )}
    </div>
  );
}
