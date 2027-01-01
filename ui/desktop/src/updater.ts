import { toast } from "@gatekeeper/shared/components/toast";
import { useCallback, useEffect, useState } from "react";

import {
  backend,
  subscribe,
  type UpdateProgress,
  type UpdaterPhase,
  type UpdaterSnapshot,
} from "./backend";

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

async function run<T>(fn: () => Promise<T>, onOk?: (value: T) => void): Promise<boolean> {
  try {
    const value = await fn();
    onOk?.(value);
    return true;
  } catch (reason) {
    toast.error((reason as Error).message);
    return false;
  }
}

export function useUpdater() {
  const [snapshot, setSnapshot] = useState<UpdaterSnapshot>();

  useEffect(
    () =>
      subscribe("update-state", setSnapshot, (isActive) => {
        void backend.updaterState().then(
          (initial) => isActive() && setSnapshot((prev) => prev ?? initial),
          () => {
            // Footer stays hidden until updater state loads.
          },
        );
      }),
    [],
  );

  const check = useCallback(() => run(backend.checkForUpdate, setSnapshot), []);

  return {
    snapshot,
    check,
    install: () => run(backend.installUpdate),
    openReleasePage: () => run(backend.openReleasePage),
    setAutoCheck: (enabled: boolean) => run(() => backend.setAutoCheck(enabled), setSnapshot),
    skip: () => run(backend.skipUpdate, setSnapshot),
    clearSkipped: () => run(backend.clearSkippedVersion, setSnapshot),
  };
}

export type UpdaterHandle = ReturnType<typeof useUpdater>;
