/**
 * Stands in for the Rust side when the dev server runs with `VITE_FIXTURES=1`. Changes last until
 * reload. `?empty` on the page address starts without connections, `?broken` with an unreadable
 * file. The invites `gk2_user`, `gk2_admin`, `gk2_service` and `gk2_seats` work, the server of
 * `gk2_unreachable` does not answer, the login name "alice" is taken and every passphrase except
 * "wrong" works.
 */
import type {
  Bridge,
  Connection,
  InvitePreview,
  NewConnection,
  OpenUpdateDialog,
  PassphraseChange,
  PassphraseStorage,
  Profile,
  ProfileEdit,
  Status,
  TunnelState,
  UpdateInfo,
  UpdateProgress,
  UpdaterSnapshot,
} from "./backend";

const params = new URLSearchParams(globalThis.location?.search);
const FINGERPRINT =
  "SHA512:q0Zb8v1mJ4nXo2sT7yKcR5uLhPwEaDfG9iBxNzVtM3QeWrYj6UkSlOpHgCd0A1FvI8bZx2nLmKtR7yQwEsUa4g";

const failed = (cause: string, reason: string) => ({ state: "failed", cause, reason }) as TunnelState;

const SAMPLES: [string, TunnelState, Partial<Profile>?][] = [
  ["Work", { state: "connected" }],
  ["Work, admin", { state: "disconnected" }, { is_admin: true, bind_port: 8081 }],
  ["Research lab", { state: "reconnecting", attempt: 3, next_in_ms: 7200 }, { bind_port: 8082 }],
  ["Staging", { state: "connecting" }, { bind_port: 8083 }],
  [
    "Office",
    failed("host_key_changed", "the server's host key is not the one from the invite"),
    { bind_port: 8084, server_host: "gate.office.example" },
  ],
  ["Old account", failed("login_rejected", "the server rejected this user name and key"), { bind_port: 8085 }],
  ["Home server", failed("port_in_use", "Port 8080 is already in use")],
  ["Gate service", { state: "connected" }, { username: "service/anna", is_admin: true, bind_port: 8086 }],
];

const connections = new Map<string, Connection>();
const remembered = new Set<string>();
const listeners = new Set<(status: Status) => void>();
const stateListeners = new Set<(snapshot: UpdaterSnapshot) => void>();
const progressListeners = new Set<(progress: UpdateProgress) => void>();
const openDialogListeners = new Set<(payload: OpenUpdateDialog) => void>();

const updateMode = params.get("update");
const sampleUpdate = (can_install: boolean): UpdateInfo => ({
  version: "0.4.0",
  notes: "### Fixed\n\n- Reconnect backoff after network sleep.\n- Clearer host key warnings.",
  date: "2026-06-01T12:00:00Z",
  can_install,
});
const initialUpdate =
  updateMode === "available" || updateMode === "notify" ? sampleUpdate(updateMode === "available") : null;
let updater: UpdaterSnapshot = {
  current_version: "0.3.6",
  phase: initialUpdate ? "available" : "idle",
  update: initialUpdate,
  error: null,
  auto_check: true,
  skipped_version: null,
};

function setUpdater(patch: Partial<UpdaterSnapshot>): UpdaterSnapshot {
  updater = { ...updater, ...patch };
  for (const listener of stateListeners) listener(updater);
  return updater;
}

async function simulateInstall() {
  if (updater.phase === "downloading" || updater.phase === "restarting") {
    return fail("an update is already being installed");
  }
  if (!updater.update) {
    return fail("no update is pending — check for updates again");
  }
  if (!updater.update.can_install) {
    return fail("this installation cannot update itself — download the new version from the release page");
  }
  setUpdater({ phase: "downloading", error: null });
  for (const downloaded of [3_000_000, 6_000_000, 9_000_000, 12_000_000]) {
    await new Promise((resolve) => setTimeout(resolve, 250));
    for (const listener of progressListeners) listener({ downloaded, total: 12_000_000 });
  }
  setUpdater({ phase: "restarting" });
}

const urlOf = ({ username, bind_addr, bind_port }: Pick<Profile, "username" | "bind_addr" | "bind_port">) =>
  username.startsWith("service/") ? null : `http://${bind_addr}:${bind_port}/v1`;

function add(profile: Omit<Profile, "id">, state: TunnelState): string {
  const id = crypto.randomUUID();
  const status = { id, passphrase_needed: false, ...state };
  connections.set(id, { profile: { ...profile, id }, url: urlOf(profile), status });
  return id;
}

if (!params.has("empty")) {
  for (const [name, state, changes] of SAMPLES) {
    add(
      {
        name,
        server_host: "gate.example.com",
        server_port: 2222,
        host_fingerprint: FINGERPRINT,
        username: "acme/alice",
        key_path: "C:\\Users\\alice\\AppData\\Roaming\\gatekeeper\\keys\\5a0c1e",
        bind_addr: "127.0.0.1",
        bind_port: 8080,
        is_admin: false,
        connect_on_start: false,
        ...changes,
      },
      state,
    );
  }
}

function publish(id: string, state: TunnelState, passphrase_needed = false) {
  const status = { id, passphrase_needed, ...state };
  const connection = connections.get(id);
  if (connection) connections.set(id, { ...connection, status });
  for (const listener of listeners) listener(status);
}

const fail = (message: string, kind = "other") => Promise.reject({ kind, message });

function connect(id: string, passphrase: string | null, remember: boolean) {
  if (passphrase === null && !remembered.has(id)) {
    publish(id, { state: "disconnected" }, true);
    return true;
  }
  publish(id, { state: "connecting" });
  if (passphrase === "wrong") {
    publish(id, { state: "disconnected" }, true);
    return fail("the passphrase is wrong or the key file is damaged");
  }
  if (remember) remembered.add(id);
  setTimeout(() => publish(id, { state: "connected" }), 1500);
  return true;
}

type Said = Pick<InvitePreview, "organization" | "name" | "username" | "is_admin">;

/** What the invites that work say. */
const INVITES: Record<string, Said> = {
  gk2_user: { organization: "Acme Corporation", name: "acme", username: "acme/alice", is_admin: false },
  gk2_admin: { organization: "Acme Corporation", name: "acme-admin", username: "acme/alice", is_admin: true },
  gk2_service: { organization: null, name: "gate.example.com-service", username: "service/anna", is_admin: true },
  gk2_seats: { organization: "Acme Corporation", name: "acme", username: null, is_admin: false },
};

function preview(text: string): InvitePreview | Promise<never> {
  const invite = text.trim();
  if (invite.startsWith("gk1_")) {
    return fail("this invite is from an older version of GateKeeper, ask for a new one");
  }
  if (!invite.startsWith("gk2_")) {
    return fail("this is not a GateKeeper invite: it must start with gk2_");
  }
  if (invite === "gk2_unreachable") {
    return fail(
      "The server gate.example.com cannot be reached. Check your internet connection or ask whoever sent you the invite.",
    );
  }
  const said = INVITES[invite];
  if (!said) return fail("the invite is damaged or incomplete, copy it again");
  return {
    ...said,
    server_host: "gate.example.com",
    server_port: 2222,
    host_fingerprint: FINGERPRINT,
    bind_addr: "127.0.0.1",
    bind_port: said.is_admin ? 8081 : 8080,
  };
}

const isUnconfirmed = (edit: { bind_addr: string; address_confirmed: boolean }) =>
  !edit.address_confirmed && !edit.bind_addr.startsWith("127.") && edit.bind_addr !== "::1";

const unconfirmed = () =>
  fail("Anyone who can reach this address can use your models.", "address_unconfirmed");

async function join(connection: NewConnection) {
  if (isUnconfirmed(connection)) return unconfirmed();
  const { invite, person, passphrase, remember, address_confirmed: _, ...choices } = connection;
  const { organization: __, username, ...read } = await preview(invite);
  if (person?.username === "alice") return fail("This name is already taken.", "login_name");
  const id = add(
    {
      ...read,
      ...choices,
      username: username ?? `acme/${person!.username}`,
      key_path: "/keys/new",
      connect_on_start: false,
    },
    { state: "disconnected" },
  );
  return connect(id, passphrase ?? "", remember);
}

function save({ address_confirmed, ...edit }: ProfileEdit, passphrase: PassphraseChange) {
  const connection = connections.get(edit.id)!;
  const isSaved = edit.bind_addr === connection.profile.bind_addr;
  if (!isSaved && isUnconfirmed({ ...edit, address_confirmed })) return unconfirmed();
  if (passphrase.action === "remember") remembered.add(edit.id);
  if (passphrase.action === "forget") remembered.delete(edit.id);
  const profile = { ...connection.profile, ...edit };
  connections.set(edit.id, { ...connection, url: urlOf(profile), profile });
}

type Args = {
  id: string;
  invite: string;
  passphrase: string | null;
  remember: boolean;
  connection: NewConnection;
};

function answer(command: string, args: Args): unknown {
  switch (command) {
    case "list_profiles":
      return params.has("broken")
        ? fail("C:\\Users\\alice\\AppData\\Roaming\\gatekeeper\\client.toml: invalid key at line 3")
        : [...connections.values()];
    case "preview_invite":
      return preview(args.invite);
    case "join":
      return join(args.connection);
    case "connect":
      return connect(args.id, args.passphrase, args.remember);
    case "disconnect":
      return publish(args.id, { state: "disconnected" });
    case "delete_profile":
      connections.delete(args.id);
      return;
    case "passphrase_storage":
      return (remembered.has(args.id) ? "remembered" : "asked") satisfies PassphraseStorage;
    case "save_profile": {
      const edit = args as unknown as { profile: ProfileEdit; passphrase: PassphraseChange };
      return save(edit.profile, edit.passphrase);
    }
    case "updater_state":
      return updater;
    case "check_for_update":
      if (updater.phase === "downloading" || updater.phase === "restarting") {
        return fail("an update is already being installed");
      }
      return initialUpdate
        ? setUpdater({ phase: "available", update: initialUpdate, error: null })
        : setUpdater({ phase: "uptodate", update: null, error: null });
    case "install_update":
      return simulateInstall();
    case "set_auto_check":
      return setUpdater({ auto_check: Boolean((args as unknown as { enabled: boolean }).enabled) });
    case "skip_update":
      return updater.update ? setUpdater({ skipped_version: updater.update.version }) : updater;
    case "clear_skipped_version":
      return setUpdater({ skipped_version: null });
    default:
      return;
  }
}

let startsOnLogin = false;
const subscribe = <T>(set: Set<(value: T) => void>) => async (listener: (value: T) => void) => {
  set.add(listener);
  return () => set.delete(listener);
};

export const bridge: Bridge = {
  invoke: async (command, args) => {
    await new Promise((resolve) => setTimeout(resolve, 300));
    return answer(command, (args ?? {}) as Args);
  },
  onStatus: subscribe(listeners),
  onUpdateState: subscribe(stateListeners),
  onUpdateProgress: subscribe(progressListeners),
  onOpenUpdateDialog: subscribe(openDialogListeners),
  autostart: {
    isEnabled: async () => startsOnLogin,
    enable: async () => {
      startsOnLogin = true;
    },
    disable: async () => {
      startsOnLogin = false;
    },
  },
};
