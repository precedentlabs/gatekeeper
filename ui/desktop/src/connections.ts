import { useCallback, useEffect, useState } from "react";

import { backend, type Connection, type Status } from "./backend";

export function isActive(status: Status): boolean {
  return status.state !== "disconnected" && status.state !== "failed";
}

/** The saved connections with their live states, and which of them ask for a passphrase. */
export function useConnections() {
  const [saved, setSaved] = useState<Connection[]>();
  const [error, setError] = useState<string>();
  /** The last event of each connection, which is newer than what the list said. */
  const [events, setEvents] = useState<Record<string, Status>>({});
  const [prompts, setPrompts] = useState<string[]>([]);

  const reload = useCallback(async () => {
    try {
      const connections = await backend.listProfiles();
      setSaved(connections);
      setError(undefined);
      return connections;
    } catch (reason) {
      setError((reason as Error).message);
      return [];
    }
  }, []);

  useEffect(() => {
    let isMounted = true;
    let stop: (() => void) | undefined;

    function ask(status: Status) {
      if (!status.passphrase_needed) return;
      setPrompts((ids) => (ids.includes(status.id) ? ids : [...ids, status.id]));
    }

    async function follow() {
      const unlisten = await backend.onStatus((status) => {
        setEvents((events) => ({ ...events, [status.id]: status }));
        ask(status);
      });
      if (!isMounted) return unlisten();
      stop = unlisten;
      // After listening, so that no change falls in between.
      for (const { status } of await reload()) if (isMounted) ask(status);
    }

    void follow();
    // The command line may have changed the file meanwhile.
    const onFocus = () => void reload();
    window.addEventListener("focus", onFocus);
    return () => {
      isMounted = false;
      stop?.();
      window.removeEventListener("focus", onFocus);
    };
  }, [reload]);

  const connections = saved?.map((connection) => ({
    ...connection,
    status: events[connection.profile.id] ?? connection.status,
  }));
  // One may have been deleted while it waited for its turn.
  const next = prompts.find((id) => connections?.some(({ profile }) => profile.id === id));
  return {
    connections,
    error,
    reload,
    /** The connection whose passphrase to ask for next. */
    prompt: connections?.find(({ profile }) => profile.id === next),
    closePrompt: () => setPrompts((ids) => ids.filter((id) => id !== next)),
  };
}
