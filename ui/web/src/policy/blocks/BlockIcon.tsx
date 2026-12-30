import type { BlockTarget } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Box, Server, User, Users } from "lucide-react";

const ICONS = { user: User, group: Users, provider: Server, model: Box };

export function BlockIcon({ kind, className }: { kind: BlockTarget["kind"]; className?: string }) {
  const Icon = ICONS[kind];
  return <Icon className={className} />;
}

/** The mark of a provider or model of the service; also in the name of its remove button. */
export const SERVICE_MARK = "from your service";

/** Stands by the name of a provider or model of the service, wherever a block of it is offered. */
export function ServiceMark({ className }: { className: string }) {
  return <span className={cn("text-micro font-normal text-muted", className)}>{SERVICE_MARK}</span>;
}
