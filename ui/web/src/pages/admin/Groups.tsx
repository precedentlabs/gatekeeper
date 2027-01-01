import type { Group, User } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useCreateGroup, useDeleteGroup, useGroups, useUpdateGroup } from "../../api/groups";
import { useUsers } from "../../api/users";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";

/** Without `group`, a new one. */
function GroupDialog({
  group,
  users,
  onClose,
}: {
  group: Group | null;
  users: User[];
  onClose: () => void;
}) {
  const create = useCreateGroup();
  const update = useUpdateGroup();
  const [name, setName] = useState(group?.name ?? "");
  /** Admin's own toggles: `true` to add, `false` to remove. Survives list refreshes. */
  const [changes, setChanges] = useState(() => new Map<number, boolean>());
  const base = new Set(group?.user_ids ?? []);
  const selected = users.map((u) => u.id).filter((id) => changes.get(id) ?? base.has(id));
  const toggle = (next: number[]) => {
    const on = new Set(next);
    setChanges(
      new Map(
        users
          .filter((u) => on.has(u.id) !== base.has(u.id))
          .map((u) => [u.id, on.has(u.id)]),
      ),
    );
  };
  return (
    <FormDialog
      title={group ? "Edit group" : "New group"}
      action={group ? "Save" : "Create group"}
      onClose={onClose}
      onSubmit={() => {
        if (!group) return create.mutateAsync({ name, user_ids: selected });
        const add_user_ids = selected.filter((id) => !base.has(id));
        const remove_user_ids = [...changes]
          .filter(([, added]) => !added)
          .map(([id]) => id);
        return update.mutateAsync({ id: group.id, name, add_user_ids, remove_user_ids });
      }}
    >
      <Field label="Name">
        {(control) => (
          <Input
            {...control}
            required
            autoFocus
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        )}
      </Field>
      <CheckList
        legend="Members"
        items={users.map((user) => ({ id: user.id, label: user.username }))}
        selected={selected}
        onChange={toggle}
        empty="There are no users yet."
      />
    </FormDialog>
  );
}

function GroupTable({ groups, users }: { groups: Group[]; users: User[] }) {
  const remove = useDeleteGroup();
  /** `null` creates. */
  const [editing, setEditing] = useState<Group | null>();
  const username = new Map(users.map((user) => [user.id, user.username]));
  return (
    <Page
      title="Groups"
      actions={
        <Button variant="primary" onClick={() => setEditing(null)}>
          New group
        </Button>
      }
    >
      <Card flush>
        {groups.length === 0 ? (
          <p className="px-5 pb-3 text-muted">
            No groups yet. A group gets the same access in a policy for all its members.
          </p>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Group</TableHead>
                <TableHead>Members</TableHead>
                <TableHead>
                  <span className="sr-only">Actions</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {groups.map((group) => (
                <TableRow key={group.id}>
                  <TableCell className="min-w-36 font-medium wrap-anywhere whitespace-normal">{group.name}</TableCell>
                  <TableCell className="whitespace-normal">
                    <div className="flex flex-wrap gap-1">
                      {group.user_ids.map((id) => (
                        <Badge key={id}>{username.get(id)}</Badge>
                      ))}
                      {group.user_ids.length === 0 && <span className="text-muted">none</span>}
                    </div>
                  </TableCell>
                  <TableCell numeric>
                    <div className="flex justify-end gap-2">
                      <Button
                        size="small"
                        aria-label={`Edit ${group.name}`}
                        onClick={() => setEditing(group)}
                      >
                        Edit
                      </Button>
                      <ConfirmButton
                        label="Delete"
                        name={`Delete ${group.name}`}
                        title="Delete group"
                        description={`${group.name} and its blocks in policies are removed. Its members keep their accounts.`}
                        action="Delete group"
                        onConfirm={() => remove.mutateAsync(group.id)}
                      />
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </Card>
      {editing !== undefined && (
        <GroupDialog
          group={editing && (groups.find((g) => g.id === editing.id) ?? editing)}
          users={users}
          onClose={() => setEditing(undefined)}
        />
      )}
    </Page>
  );
}

export function Groups() {
  const groups = useGroups();
  const users = useUsers();
  return (
    <Loaded query={groups}>
      {(list) => (
        <Loaded query={users}>{(known) => <GroupTable groups={list} users={known} />}</Loaded>
      )}
    </Loaded>
  );
}
