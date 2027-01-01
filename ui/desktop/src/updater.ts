import { toast } from "@gatekeeper/shared/components/toast";
import { useCallback, useEffect, useState } from "react";

import { backend, type UpdateProgress, type UpdaterPhase, type UpdaterSnapshot } from "./backend";

export const isInstalling = (phase: UpdaterPhase): boolean =>
  phase === "downloading" || phase === "restarting";

export const isBusy = (phase: UpdaterPhase): boolean => phase === "checking" || isInstalling(phase);

export const canStartInstall = (snapshot: UpdaterSnapshot): boolean =>
  snapshot.phase === "available" && snapshot.update?.can_install === true;

export const pillVersion = (snapshot: UpdaterSnapshot | undefined): string | null =>
  snapshot?.update && snapshot.update.version !== snapshot.skipped_version ? snapshot.update.version : null;

export const progressPct = (progress: UpdateProgress | null): number | null =>
  progress?.total && progress.total > 0
    ? Math.max(0, Math.min(100, Math.floor((progress.downloaded / progress.total) * 100)))
    : null;

export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "—";
  if (n < 1024) return `${Math.round(n)} B`;
  if (n < 1024 * 1024) return `${Math.round(n / 1024)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

export function useUpdater() {
  const [snapshot, setSnapshot] = useState<UpdaterSnapshot>();
  const [progress, setProgress] = useState<UpdateProgress | null>(null);

  useEffect(() => {
    let isMounted = true;
    const stops: (() => void)[] = [];
    async function follow() {
      const stopState = await backend.onUpdateState((next) => {
        if (!isMounted) return;
        setSnapshot(next);
        if (next.phase !== "downloading") setProgress(null);
      });
      if (!isMounted) return stopState();
      stops.push(stopState);
      const stopProgress = await backend.onUpdateProgress((next) => {
        if (isMounted) setProgress(next);
      });
      if (!isMounted) return stopProgress();
      stops.push(stopProgress);
      try {
        const initial = await backend.updaterState();
        if (isMounted) setSnapshot((prev) => prev ?? initial);
      } catch {
        // Footer stays hidden until updater state loads.
      }
    }
    void follow();
    return () => {
      isMounted = false;
      for (const stop of stops) stop();
    };
  }, []);

  const run = useCallback(async <T>(fn: () => Promise<T>, onOk?: (value: T) => void) => {
    try {
      const value = await fn();
      onOk?.(value);
      return true;
    } catch (reason) {
      toast.error((reason as Error).message);
      return false;
    }
  }, []);

  const check = useCallback(() => run(backend.checkForUpdate, setSnapshot), [run]);
  const install = useCallback(() => {
    setProgress(null);
    return run(backend.installUpdate);
  }, [run]);
  const openReleasePage = useCallback(() => run(backend.openReleasePage), [run]);
  const setAutoCheck = useCallback(
    (enabled: boolean) => run(() => backend.setAutoCheck(enabled), setSnapshot),
    [run],
  );
  const skip = useCallback(() => run(backend.skipUpdate, setSnapshot), [run]);
  const clearSkipped = useCallback(() => run(backend.clearSkippedVersion, setSnapshot), [run]);

  return { snapshot, progress, check, install, openReleasePage, setAutoCheck, skip, clearSkipped };
}
