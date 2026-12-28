import type { BlockTarget } from "@gatekeeper/shared/api";
import { Box, Server, User, Users } from "lucide-react";

const ICONS = { user: User, group: Users, provider: Server, model: Box };

export function BlockIcon({ kind, className }: { kind: BlockTarget["kind"]; className?: string }) {
  const Icon = ICONS[kind];
  return <Icon className={className} />;
}
