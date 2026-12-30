import type { Group, User } from "@gatekeeper/shared/api";
import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { useState } from "react";

import { useCreateUser } from "../../../api/users";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";

type NewUserDialogProps = {
  title: string;
  /** Without groups to choose from, the invite is an admin invite. */
  groups?: Group[] | undefined;
  /** The invite follows at once, so a new user ends with something to send. */
  onCreated: (user: User, adminInvite: boolean) => void;
  onClose: () => void;
};

export function NewUserDialog({ title, groups, onCreated, onClose }: NewUserDialogProps) {
  const create = useCreateUser();
  const [username, setUsername] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [groupIds, setGroupIds] = useState<number[]>([]);
  const [adminInvite, setAdminInvite] = useState(!groups);

  return (
    <FormDialog
      title={title}
      action="Create user and invite"
      onClose={onClose}
      onSubmit={async () => {
        const user = await create.mutateAsync({
          username,
          display_name: displayName,
          group_ids: groupIds,
          ends_at: null,
        });
        onCreated(user, adminInvite);
      }}
    >
      <Field label="Username" help="The SSH user name. It cannot be changed later.">
        {(control) => (
          <Input
            {...control}
            required
            autoFocus
            value={username}
            onChange={(event) => setUsername(event.target.value)}
          />
        )}
      </Field>
      <Field label="Display name">
        {(control) => (
          <Input
            {...control}
            value={displayName}
            onChange={(event) => setDisplayName(event.target.value)}
          />
        )}
      </Field>
      {groups && (
        <>
          <CheckList
            legend="Groups"
            items={groups.map((group) => ({ id: group.id, label: group.name }))}
            selected={groupIds}
            onChange={setGroupIds}
            empty="There are no groups yet."
          />
          <label className="flex cursor-pointer items-center gap-2">
            <Checkbox
              checked={adminInvite}
              onCheckedChange={(checked) => setAdminInvite(checked === true)}
            />
            Make it an admin invite
          </label>
        </>
      )}
    </FormDialog>
  );
}
