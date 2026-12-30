import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gatekeeper/shared/components/dropdown-menu";
import { toast } from "@gatekeeper/shared/components/toast";
import { Bot, Ellipsis, ExternalLink } from "lucide-react";
import { useEffect, useState } from "react";

import { backend, type Connection, type Failure, sentence, type Status } from "./backend";
import { Notice } from "./Notice";

const LOOKS: Record<Status["state"], { label: string; dot: string }> = {
  disconnected: { label: "Not connected", dot: "bg-offline" },
  connecting: { label: "Connecting", dot: "animate-pulse bg-warning" },
  connected: { label: "Connected", dot: "bg-success" },
  reconnecting: { label: "Reconnecting", dot: "animate-pulse bg-warning" },
  failed: { label: "Failed", dot: "bg-danger" },
};

const ADVICE: Record<Failure, string> = {
  host_key_changed:
    "Someone may be impersonating the server, so GateKeeper did not log in. Ask your admin in person or by phone whether the server has a new key. If it has, delete this connection and add it again with a new invite. If not, stay disconnected.",
  login_rejected:
    "Your account may be disabled, your organization suspended, or this computer's key removed. Ask your admin; for a removed key you need a new invite.",
  wrong_server: "Check the server address and port under Edit, or ask your admin for the right ones.",
  port_in_use:
    "Another program uses this port. Close that program, or choose another local port under Edit.",
  other: "Check the settings under Edit, then connect again.",
};

/** Counts down to the next attempt; `null` while it runs. */
function useCountdown(status: Status): number | null {
  const [now, setNow] = useState(Date.now);
  const [seen, setSeen] = useState({ status, at: now });
  if (seen.status !== status) {
    const at = Date.now();
    setSeen({ status, at });
    setNow(at);
  }
  const waits = status.state === "reconnecting";
  useEffect(() => {
    if (!waits) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [waits]);
  if (status.state !== "reconnecting") return null;
  const left = Math.ceil((seen.at + status.next_in_ms - now) / 1000);
  return left > 0 ? left : null;
}

function Problem({ status, server, onEdit }: { status: Status; server: string; onEdit: () => void }) {
  if (status.state === "reconnecting") {
    return (
      <p className="text-label text-muted">
        {server} cannot be reached. Local requests wait up to 30 seconds for the connection.
      </p>
    );
  }
  if (status.state !== "failed") return null;
  if (status.cause === "host_key_changed") {
    return (
      <Notice tone="security" title="Security warning: this server has a different key">
        <p>{ADVICE.host_key_changed}</p>
      </Notice>
    );
  }
  return (
    <Notice
      tone="danger"
      title={sentence(status.reason)}
      action={
        status.cause === "login_rejected" ? undefined : (
          <Button size="small" onClick={onEdit}>
            Edit connection
          </Button>
        )
      }
    >
      <p>{ADVICE[status.cause]}</p>
    </Notice>
  );
}

type ConnectionCardProps = { connection: Connection; onEdit: () => void; onDelete: () => void };

export function ConnectionCard({ connection, onEdit, onDelete }: ConnectionCardProps) {
  const { profile, status, url } = connection;
  const { id, name } = profile;
  const { label, dot } = LOOKS[status.state];
  const countdown = useCountdown(status);
  const server = `${profile.server_host}:${profile.server_port}`;
  const isActive = status.state !== "disconnected" && status.state !== "failed";
  const isSuspicious = status.state === "failed" && status.cause === "host_key_changed";

  const run = (action: Promise<unknown>) => {
    action.catch((error: Error) => toast.error(error.message));
  };

  return (
    <Card aria-label={name} className="flex flex-col gap-3">
      <div className="flex items-start gap-3">
        <span aria-hidden className={cn("mt-1.5 size-2.5 shrink-0 rounded-full", dot)} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h2 className="truncate text-title font-semibold">{name}</h2>
            {profile.is_admin && <Badge>admin</Badge>}
          </div>
          <p className="truncate text-label text-muted">
            {profile.username} at {server}
          </p>
          <p className="mt-1 text-label">
            <span role="status" className={cn(status.state === "failed" && "text-danger")}>
              <span className="sr-only">{name}: </span>
              {status.passphrase_needed ? "Needs your passphrase" : label}
            </span>
            {status.state === "reconnecting" && (
              <span className="text-muted">
                {countdown === null ? ", trying now" : ` in ${countdown} s`}, attempt{" "}
                {status.attempt}
              </span>
            )}
          </p>
        </div>
        <Button
          variant={isActive || isSuspicious ? "default" : "primary"}
          onClick={(event) => {
            // The label has changed by the second click of a double click, which would undo the first.
            if (event.detail > 1) return;
            run(isActive ? backend.disconnect(id) : backend.connect(id, null, false));
          }}
        >
          {isActive ? "Disconnect" : "Connect"}
        </Button>
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon" className="mt-0.5" aria-label={`More for ${name}`}>
              <Ellipsis />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem onSelect={onEdit}>Edit</DropdownMenuItem>
            <DropdownMenuItem danger onSelect={onDelete}>
              Delete
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <Problem status={status} server={server} onEdit={onEdit} />
      <div className="flex flex-wrap items-center gap-2 border-t border-hairline-faint pt-3">
        {url !== null && (
          <>
            <div className="flex min-w-0 flex-1 basis-60 items-center gap-1">
              <code
                className={cn("truncate font-mono text-label", status.state !== "connected" && "text-muted")}
              >
                {url}
              </code>
              <CopyButton text={url} label={`Copy URL of ${name}`} write={() => backend.copyUrl(id, "api")} />
            </div>
            <Button
              size="small"
              aria-label={`Copy agent skill URL of ${name}`}
              onClick={() =>
                run(backend.copyUrl(id, "skill").then(() => toast.success("Agent skill URL copied")))
              }
            >
              <Bot />
              Copy agent skill URL
            </Button>
          </>
        )}
        <Button
          size="small"
          className={url === null ? "ml-auto" : undefined}
          disabled={status.state !== "connected"}
          onClick={() => run(backend.openDashboard(id))}
        >
          <ExternalLink />
          Open dashboard
        </Button>
      </div>
    </Card>
  );
}
