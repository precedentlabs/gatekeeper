import type { Group, User } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { ConfirmDialog } from "@gatekeeper/shared/components/confirm-dialog";
import { Page } from "@gatekeeper/shared/components/page";
import { Switch } from "@gatekeeper/shared/components/switch";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { toast } from "@gatekeeper/shared/components/toast";
import { formatDate } from "@gatekeeper/shared/format";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useGroups } from "../../api/groups";
import { useUpdateUser, useUsers } from "../../api/users";
import { useIsService } from "../../api/scope";
import { isAccessOver } from "../../policy/catalog";
import { InviteDialog } from "./users/InviteDialog";
import { InvitePeople, type SeatCode, SeatCodeDialog } from "./users/InvitePeople";
import { NewUserDialog } from "./users/NewUserDialog";
import { SeatInvites } from "./users/SeatInvites";
import { UserSheet } from "./users/UserSheet";

/** The users of a realm; the service has no groups and no seat codes. */
export function UserTable({ users, groups }: { users: User[]; groups: Group[] }) {
  const isOfService = useIsService();
  const update = useUpdateUser();
  /** `ask`: one person or several. The service's admins are always made one by one. */
  const [creating, setCreating] = useState<"ask" | "one">();
  const [seatCode, setSeatCode] = useState<SeatCode>();
  const [openId, setOpenId] = useState<number>();
  const [invite, setInvite] = useState<{ id: number; username: string; isAdmin: boolean }>();
  const [disabling, setDisabling] = useState<User>();
  const open = users.find((user) => user.id === openId);
  const groupName = new Map(groups.map((group) => [group.id, group.name]));

  const enabling = (user: User, enabled: boolean) => ({
    id: user.id,
    display_name: user.display_name,
    group_ids: user.group_ids,
    ends_at: user.ends_at,
    enabled,
  });

  return (
    <Page
      title={isOfService ? "Service admins" : "Users"}
      actions={
        <Button variant="primary" onClick={() => setCreating(isOfService ? "one" : "ask")}>
          {isOfService ? "New service admin" : "Invite people"}
        </Button>
      }
    >
      <Card flush>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>User</TableHead>
              {!isOfService && <TableHead>Groups</TableHead>}
              <TableHead>Created</TableHead>
              <TableHead>Enabled</TableHead>
              <TableHead>
                <span className="sr-only">Actions</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {users.map((user) => (
              <TableRow key={user.id}>
                <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                  <p className="font-medium">{user.display_name || user.username}</p>
                  <p className="text-label text-muted">{user.username}</p>
                </TableCell>
                {!isOfService && (
                  <TableCell className="whitespace-normal">
                    <div className="flex flex-wrap gap-1">
                      {user.group_ids.map((id) => (
                        <Badge key={id} className="wrap-anywhere whitespace-normal">{groupName.get(id)}</Badge>
                      ))}
                    </div>
                  </TableCell>
                )}
                <TableCell>{formatDate(user.created_at)}</TableCell>
                <TableCell>
                  <div className="flex items-center gap-2">
                    <Switch
                      aria-label={`${user.username} enabled`}
                      checked={user.enabled}
                      onCheckedChange={(enabled) =>
                        enabled
                          ? update.mutate(enabling(user, true), {
                              onError: (error) => toast.error(error.message),
                            })
                          : setDisabling(user)
                      }
                    />
                    {user.ends_at !== null && (
                      <span className="text-label text-muted">
                        {isAccessOver(user) ? "Access ended" : "Until"} {formatDate(user.ends_at)}
                      </span>
                    )}
                  </div>
                </TableCell>
                <TableCell numeric>
                  <Button
                    size="small"
                    aria-label={`Keys and invites of ${user.username}`}
                    onClick={() => setOpenId(user.id)}
                  >
                    Keys and invites
                  </Button>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Card>
      {!isOfService && <SeatInvites groupName={groupName} />}

      {open && (
        <UserSheet
          key={open.id}
          user={open}
          groups={groups}
          onInvite={(isAdmin) => setInvite({ id: open.id, username: open.username, isAdmin })}
          onClose={() => setOpenId(undefined)}
        />
      )}
      {creating === "ask" && (
        <InvitePeople
          groups={groups}
          onOnePerson={() => setCreating("one")}
          onSeatCode={setSeatCode}
          onClose={() => setCreating(undefined)}
        />
      )}
      {seatCode && <SeatCodeDialog code={seatCode} onClose={() => setSeatCode(undefined)} />}
      {creating === "one" && (
        <NewUserDialog
          title={isOfService ? "New service admin" : "New user"}
          groups={isOfService ? undefined : groups}
          onClose={() => setCreating(undefined)}
          onCreated={(user, isAdmin) =>
            setInvite({ id: user.id, username: user.username, isAdmin })
          }
        />
      )}
      {invite && (
        <InviteDialog user={invite} isAdmin={invite.isAdmin} onClose={() => setInvite(undefined)} />
      )}
      <ConfirmDialog
        open={disabling !== undefined}
        onOpenChange={(next) => !next && setDisabling(undefined)}
        title="Disable user"
        description={`${disabling?.username} cannot connect until enabled again. Open tunnels drop at once.`}
        action="Disable user"
        onConfirm={() => update.mutateAsync(enabling(disabling!, false))}
      />
    </Page>
  );
}

export function Users() {
  const users = useUsers();
  const groups = useGroups();
  return (
    <Loaded query={users}>
      {(list) => (
        <Loaded query={groups}>{(known) => <UserTable users={list} groups={known} />}</Loaded>
      )}
    </Loaded>
  );
}
