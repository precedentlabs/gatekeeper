import { cn } from "@gatekeeper/shared/cn";
import { Button } from "@gatekeeper/shared/components/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@gatekeeper/shared/components/dialog";
import { Switch } from "@gatekeeper/shared/components/switch";
import { useEffect, useState } from "react";

import {
  sentence,
  subscribe,
  type UpdateProgress,
  type UpdaterPhase,
  type UpdaterSnapshot,
} from "./backend";
import { Notice } from "./Notice";
import {
  canStartInstall,
  formatBytes,
  isBusy,
  isInstalling,
  progressPct,
  type UpdaterHandle,
} from "./updater";

const STATUS_TEXT: Partial<Record<UpdaterPhase, string>> = {
  idle: "Not checked yet.",
  checking: "Checking for updates…",
  uptodate: "You are on the latest version.",
};

type UpdateDialogProps = {
  snapshot: UpdaterSnapshot;
  updater: UpdaterHandle;
  activeConnections: number;
  onClose: () => void;
};

export function UpdateDialog({ snapshot, updater, activeConnections, onClose }: UpdateDialogProps) {
  const { update, phase, error } = snapshot;
  const inFlight = isInstalling(phase);
  const [progress, setProgress] = useState<UpdateProgress | null>(null);
  const activeProgress = phase === "downloading" ? progress : null;
  const pct = phase === "restarting" ? 100 : progressPct(activeProgress);
  const releaseDate = update?.date?.match(/^\d{4}-\d{2}-\d{2}/)?.[0];

  // Subscribe only while this dialog is open, so chunk ticks never re-render the rest of App.
  useEffect(() => subscribe("update-progress", setProgress), []);

  useEffect(() => {
    if (phase !== "downloading") setProgress(null);
  }, [phase]);

  return (
    <Dialog open onOpenChange={(next) => !next && !inFlight && onClose()}>
      <DialogContent dismissible={!inFlight}>
        <DialogTitle>Updates</DialogTitle>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <DialogDescription>GateKeeper v{snapshot.current_version}</DialogDescription>
          <Button size="small" disabled={isBusy(phase)} onClick={() => void updater.check()}>
            Check again
          </Button>
        </div>

        {update === null ? (
          STATUS_TEXT[phase] ? (
            <p className="text-muted">{STATUS_TEXT[phase]}</p>
          ) : (
            <Notice tone="danger" title="Update check failed">
              <p className="break-words">{sentence(error ?? "update check failed")}</p>
            </Notice>
          )
        ) : (
          <div className="flex flex-col gap-3">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h3 className="text-title font-semibold">v{update.version} available</h3>
              {releaseDate && <span className="text-label text-muted">{releaseDate}</span>}
            </div>
            {update.notes && (
              <pre className="max-h-56 overflow-y-auto rounded-md border bg-inset p-3 font-mono text-label whitespace-pre-wrap break-words select-text">
                {update.notes}
              </pre>
            )}
            {error && (
              <Notice tone="danger" title="Update failed">
                <p className="break-words">{sentence(error)}</p>
              </Notice>
            )}
            {!update.can_install && (
              <p className="text-label text-muted">
                This installation is managed outside the app (such as a system package or development
                build). Download the new version from the release page.
              </p>
            )}
            {update.can_install && activeConnections > 0 && !inFlight && (
              <Notice
                tone="warning"
                title={`${activeConnections} active ${activeConnections === 1 ? "connection" : "connections"}`}
              >
                <p>
                  Installing and restarting will disconnect{" "}
                  {activeConnections === 1 ? "this tunnel" : "these tunnels"}.
                </p>
              </Notice>
            )}
            {inFlight && (
              <div className="flex flex-col gap-1.5">
                <div
                  role="progressbar"
                  aria-label="Download progress"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={pct ?? undefined}
                  className="h-2 w-full overflow-hidden rounded-full bg-inset"
                >
                  <div
                    className={cn("h-full bg-accent transition-[width]", pct === null && "w-1/2 animate-pulse")}
                    style={pct === null ? undefined : { width: `${pct}%` }}
                  />
                </div>
                <p className="text-label text-muted">
                  {phase === "restarting"
                    ? "Restarting…"
                    : activeProgress
                      ? `${formatBytes(activeProgress.downloaded)}${activeProgress.total ? ` / ${formatBytes(activeProgress.total)}` : ""}`
                      : "Starting download…"}
                </p>
              </div>
            )}
          </div>
        )}

        {!inFlight && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-hairline-faint pt-3">
            <label className="flex cursor-pointer items-center gap-2.5 text-label">
              <Switch checked={snapshot.auto_check} onCheckedChange={(v) => void updater.setAutoCheck(v)} />
              Check for updates automatically
            </label>
            {snapshot.skipped_version !== null && (
              <div className="flex items-center gap-2 text-label text-muted">
                <span>Skipped v{snapshot.skipped_version}</span>
                <Button size="small" variant="ghost" onClick={() => void updater.clearSkipped()}>
                  Clear skipped
                </Button>
              </div>
            )}
          </div>
        )}

        {update !== null && !inFlight && (
          <DialogFooter>
            {snapshot.skipped_version !== update.version && (
              <Button variant="ghost" onClick={() => void updater.skip().then((ok) => ok && onClose())}>
                Skip this version
              </Button>
            )}
            <Button variant="ghost" onClick={onClose}>
              Later
            </Button>
            {update.can_install ? (
              <>
                <Button onClick={() => void updater.openReleasePage()}>Release page</Button>
                <Button
                  variant="primary"
                  disabled={!canStartInstall(snapshot)}
                  onClick={() => {
                    setProgress(null);
                    void updater.install();
                  }}
                >
                  Install and restart
                </Button>
              </>
            ) : (
              <Button variant="primary" onClick={() => void updater.openReleasePage()}>
                Open release page
              </Button>
            )}
          </DialogFooter>
        )}
      </DialogContent>
    </Dialog>
  );
}
