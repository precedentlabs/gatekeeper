/** The commands and events of `src-tauri`. */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import * as autostart from "@tauri-apps/plugin-autostart";

export type Profile = {
  id: string;
  name: string;
  server_host: string;
  server_port: number;
  host_fingerprint: string;
  username: string;
  key_path: string;
  bind_addr: string;
  bind_port: number;
  is_admin: boolean;
  connect_on_start: boolean;
};

export type Failure =
  | "host_key_changed"
  | "login_rejected"
  | "wrong_server"
  | "port_in_use"
  | "other";

export type TunnelState =
  | { state: "disconnected" }
  | { state: "connecting" }
  | { state: "connected" }
  | { state: "reconnecting"; attempt: number; next_in_ms: number }
  | { state: "failed"; cause: Failure; reason: string };

export type Status = { id: string; passphrase_needed: boolean } & TunnelState;

/** `url` is null for a service admin, who may use no model and so has nothing to enter in a program. */
export type Connection = { profile: Profile; url: string | null; status: Status };

/**
 * `organization` is null for the service; `username` for a seat code, whose user says who they are.
 */
export type InvitePreview = Pick<
  Profile,
  | "name"
  | "server_host"
  | "server_port"
  | "host_fingerprint"
  | "is_admin"
  | "bind_addr"
  | "bind_port"
> & { organization: string | null; username: string | null };

/** Who takes the seat of a seat code; `username` is the login name they choose. */
export type Person = { first_name: string; last_name: string; username: string };

export type NewConnection = Pick<Profile, "name" | "bind_addr" | "bind_port"> & {
  invite: string;
  person: Person | null;
  passphrase: string | null;
  remember: boolean;
  address_confirmed: boolean;
};

export type ProfileEdit = Omit<Profile, "host_fingerprint" | "is_admin"> & {
  address_confirmed: boolean;
};

export type PassphraseChange =
  | { action: "keep" }
  | { action: "forget" }
  | { action: "remember"; passphrase: string };

export type PassphraseStorage = "not_needed" | "asked" | "remembered";

export type UpdateInfo = { version: string; notes: string | null; date: string | null; can_install: boolean };
export type UpdaterPhase =
  | "idle"
  | "checking"
  | "available"
  | "uptodate"
  | "error"
  | "downloading"
  | "restarting";
export type UpdaterSnapshot = {
  current_version: string;
  phase: UpdaterPhase;
  update: UpdateInfo | null;
  error: string | null;
  auto_check: boolean;
  skipped_version: string | null;
};
export type UpdateProgress = { downloaded: number; total: number | null };
export type OpenUpdateDialog = { check: boolean };

export type Bridge = {
  invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown>;
  onStatus: (listener: (status: Status) => void) => Promise<() => void>;
  onUpdateState: (listener: (snapshot: UpdaterSnapshot) => void) => Promise<() => void>;
  onUpdateProgress: (listener: (progress: UpdateProgress) => void) => Promise<() => void>;
  onOpenUpdateDialog: (listener: (payload: OpenUpdateDialog) => void) => Promise<() => void>;
  autostart: Pick<typeof autostart, "isEnabled" | "enable" | "disable">;
};

/** `VITE_FIXTURES=1` on the dev server runs without Tauri; builds drop the branch and its module. */
async function loadBridge(): Promise<Bridge> {
  if (import.meta.env.DEV && import.meta.env.VITE_FIXTURES === "1") {
    return (await import("./fixtures")).bridge;
  }
  const on = <T>(name: string) => (listener: (payload: T) => void) =>
    listen<T>(name, (event) => listener(event.payload));
  return {
    invoke,
    onStatus: on<Status>("tunnel-status"),
    onUpdateState: on<UpdaterSnapshot>("update-state"),
    onUpdateProgress: on<UpdateProgress>("update-progress"),
    onOpenUpdateDialog: on<OpenUpdateDialog>("open-update-dialog"),
    autostart,
  };
}

const bridge = loadBridge();

/** A failed command, with a message for the user. */
export class CommandError extends Error {
  readonly kind: string;

  constructor(kind: string, message: string) {
    super(message);
    this.name = "CommandError";
    this.kind = kind;
  }
}

/** Reasons from Rust start small and have no full stop. */
export function sentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1) + (text.endsWith(".") ? "" : ".");
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await bridge;
  try {
    return (await invoke(command, args)) as T;
  } catch (reason) {
    // Tauri itself rejects with plain text.
    if (typeof reason === "string") throw new CommandError("other", sentence(reason));
    const { kind, message } = reason as { kind: string; message: string };
    throw new CommandError(kind, sentence(message));
  }
}

export const backend = {
  listProfiles: () => call<Connection[]>("list_profiles"),
  previewInvite: (invite: string) => call<InvitePreview>("preview_invite", { invite }),
  /** Both resolve to false when the passphrase should be remembered and the keychain refused. */
  join: (connection: NewConnection) => call<boolean>("join", { connection }),
  connect: (id: string, passphrase: string | null, remember: boolean) =>
    call<boolean>("connect", { id, passphrase, remember }),
  saveProfile: (profile: ProfileEdit, passphrase: PassphraseChange) =>
    call<void>("save_profile", { profile, passphrase }),
  deleteProfile: (id: string) => call<void>("delete_profile", { id }),
  passphraseStorage: (id: string) => call<PassphraseStorage>("passphrase_storage", { id }),
  disconnect: (id: string) => call<void>("disconnect", { id }),
  /** Puts the base URL for client programs, or the skill file's, on the clipboard. */
  copyUrl: (id: string, address: "api" | "skill") => call<void>("copy_url", { id, address }),
  openDashboard: (id: string) => call<void>("open_dashboard", { id }),
  onStatus: async (listener: (status: Status) => void) => (await bridge).onStatus(listener),
  updaterState: () => call<UpdaterSnapshot>("updater_state"),
  checkForUpdate: () => call<UpdaterSnapshot>("check_for_update"),
  installUpdate: () => call<void>("install_update"),
  openReleasePage: () => call<void>("open_release_page"),
  setAutoCheck: (enabled: boolean) => call<UpdaterSnapshot>("set_auto_check", { enabled }),
  skipUpdate: () => call<UpdaterSnapshot>("skip_update"),
  clearSkippedVersion: () => call<UpdaterSnapshot>("clear_skipped_version"),
  onUpdateState: async (fn: (s: UpdaterSnapshot) => void) => (await bridge).onUpdateState(fn),
  onUpdateProgress: async (fn: (p: UpdateProgress) => void) => (await bridge).onUpdateProgress(fn),
  onOpenUpdateDialog: async (fn: (p: OpenUpdateDialog) => void) => (await bridge).onOpenUpdateDialog(fn),
  startsOnLogin: async () => (await bridge).autostart.isEnabled(),
  setStartsOnLogin: async (enabled: boolean) => {
    const { autostart } = await bridge;
    await (enabled ? autostart.enable() : autostart.disable());
  },
};
