import type { Group, User, UserKey } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetTitle,
} from "@gatekeeper/shared/components/sheet";
import { toast } from "@gatekeeper/shared/components/toast";
import { formatDate, formatDateTime } from "@gatekeeper/shared/format";
import { type FormEvent, useContext, useState } from "react";

import { Loaded } from "../../../api/Loaded";
import { ScopeContext, useIsService } from "../../../api/scope";
import {
  useCreateUserKey,
  useDeleteUser,
  useDeleteUserKey,
  useUpdateUser,
  useUpdateUserKey,
  useUserKeys,
} from "../../../api/users";
import { dateInput, midnightOf } from "../../../api/usage";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { TokenList } from "../../../tokens/TokenList";

type UserSheetProps = {
  user: User;
  groups: Group[];
  onInvite: (isAdmin: boolean) => void;
  onClose: () => void;
};

function Profile({ user, groups }: { user: User; groups: Group[] }) {
  const isOfService = useIsService();
  const update = useUpdateUser();
  // Only what was edited: another admin may change the rest while the sheet is open.
  const [edits, setEdits] = useState<{ displayName?: string; groupIds?: number[]; day?: string }>({});
  const storedDay = user.ends_at === null ? "" : dateInput.format(user.ends_at);
  const { displayName = user.display_name, groupIds = user.group_ids, day = storedDay } = edits;
  // An unchanged day keeps the stored time, which may end that day in another time zone.
  const endsAt = day === storedDay ? user.ends_at : endOfDay(day);

  function save(event: FormEvent) {
    event.preventDefault();
    update.mutate(
      {
        id: user.id,
        enabled: user.enabled,
        display_name: displayName,
        group_ids: groupIds,
        ends_at: endsAt,
      },
      {
        onSuccess: () => {
          toast.success("User saved");
          // Unless something was edited since.
          setEdits((now) => (now === edits ? {} : now));
        },
      },
    );
  }

  return (
    <form onSubmit={save} className="flex flex-col items-start gap-3">
      <Field label="Display name">
        {(control) => (
          <Input
            {...control}
            value={displayName}
            onChange={(event) => setEdits({ ...edits, displayName: event.target.value })}
          />
        )}
      </Field>
      {!isOfService && (
        <CheckList
          legend="Groups"
          items={groups.map((group) => ({ id: group.id, label: group.name }))}
          selected={groupIds}
          onChange={(groupIds) => setEdits({ ...edits, groupIds })}
          empty="There are no groups yet."
        />
      )}
      <Field
        label="Access ends"
        help={endsAt === null ? "Access has no end." : `Until ${formatDateTime(endsAt)}.`}
      >
        {(control) => (
          <Input
            {...control}
            type="date"
            max="9999-12-29"
            className="w-40"
            value={day}
            onChange={(event) => setEdits({ ...edits, day: event.target.value })}
          />
        )}
      </Field>
      {update.error && (
        <p role="alert" className="text-label text-danger">
          {update.error.message}
        </p>
      )}
      <Button type="submit" size="small" disabled={update.isPending}>
        Save
      </Button>
    </form>
  );
}

/** The last millisecond of that day in the browser's time zone; `null` without a day. */
function endOfDay(day: string): number | null {
  return day ? midnightOf(day, 1) - 1 : null;
}

function PasteKeyDialog({ userId, onClose }: { userId: number; onClose: () => void }) {
  // A service admin has only admin keys.
  const isOfService = useIsService();
  const create = useCreateUserKey(userId);
  const [name, setName] = useState("");
  const [publicKey, setPublicKey] = useState("");
  const [isAdmin, setIsAdmin] = useState(isOfService);
  return (
    <FormDialog
      title="Paste public key"
      action="Add key"
      onClose={onClose}
      onSubmit={() =>
        create.mutateAsync({ name, public_key: publicKey.trim(), is_admin: isAdmin })
      }
    >
      <Field label="Key name" help="Such as the machine it lives on.">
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
      <Field label="Public key" help="One line starting with ssh-mldsa87-p384.">
        {(control) => (
          <Input
            {...control}
            required
            className="font-mono"
            spellCheck={false}
            value={publicKey}
            onChange={(event) => setPublicKey(event.target.value)}
          />
        )}
      </Field>
      {!isOfService && (
        <label className="flex cursor-pointer items-center gap-2">
          <Checkbox checked={isAdmin} onCheckedChange={(checked) => setIsAdmin(checked === true)} />
          Admin key
        </label>
      )}
    </FormDialog>
  );
}

function Keys({ userId }: { userId: number }) {
  const isOfService = useIsService();
  const keys = useUserKeys(userId);
  const update = useUpdateUserKey(userId);
  const remove = useDeleteUserKey(userId);
  const [pasting, setPasting] = useState(false);

  const row = (key: UserKey) => (
    <li key={key.id} className="flex flex-col gap-1 border-t py-3">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">{key.name}</span>
        {key.is_admin && <Badge tone="warning">admin</Badge>}
        <div className="ml-auto flex gap-2">
          {!isOfService && (
            <ConfirmButton
              label={key.is_admin ? "Remove admin" : "Make admin"}
              name={`${key.is_admin ? "Remove admin from" : "Make admin"} ${key.name}`}
              title={key.is_admin ? "Remove admin rights" : "Make this an admin key"}
              description={
                key.is_admin
                  ? `${key.name} can no longer manage GateKeeper. Its tunnel drops at once.`
                  : `Whoever holds ${key.name} can manage GateKeeper. Its tunnel drops at once.`
              }
              action={key.is_admin ? "Remove admin" : "Make admin"}
              onConfirm={() =>
                update.mutateAsync({ id: key.id, name: key.name, is_admin: !key.is_admin })
              }
            />
          )}
          <ConfirmButton
            label="Delete"
            name={`Delete key ${key.name}`}
            title="Delete key"
            description={`${key.name} stops working at once.`}
            action="Delete key"
            onConfirm={() => remove.mutateAsync(key.id)}
          />
        </div>
      </div>
      <code className="truncate font-mono text-label text-muted" title={key.fingerprint}>
        {key.fingerprint}
      </code>
      <p className="text-label text-muted">
        Added {formatDate(key.created_at)} ·{" "}
        {key.last_used_at === null ? "never used" : `last used ${formatDateTime(key.last_used_at)}`}
      </p>
    </li>
  );

  return (
    <section className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <h3 className="font-semibold">Keys</h3>
        <Button size="small" className="ml-auto" onClick={() => setPasting(true)}>
          Paste public key
        </Button>
      </div>
      <Loaded query={keys}>
        {(list) =>
          list.length === 0 ? (
            <p className="text-muted">No keys yet. An invite creates the first one.</p>
          ) : (
            <ul>{list.map(row)}</ul>
          )
        }
      </Loaded>
      {pasting && <PasteKeyDialog userId={userId} onClose={() => setPasting(false)} />}
    </section>
  );
}

/** Everything about one user. */
export function UserSheet({ user, groups, onInvite, onClose }: UserSheetProps) {
  const remove = useDeleteUser();
  const base = useContext(ScopeContext);
  const isOfService = useIsService();
  return (
    <Sheet open onOpenChange={(open) => !open && onClose()}>
      <SheetContent className="w-140 gap-6">
        <div>
          <SheetTitle>{user.display_name || user.username}</SheetTitle>
          <SheetDescription>{user.username}</SheetDescription>
        </div>
        <Profile user={user} groups={groups} />
        <section className="flex flex-col gap-2">
          <h3 className="font-semibold">Invite</h3>
          <p className="text-label text-muted">
            A one-time code that registers a new key on their machine.
          </p>
          <div className="flex gap-2">
            {!isOfService && (
              <Button size="small" onClick={() => onInvite(false)}>
                New invite
              </Button>
            )}
            <Button size="small" onClick={() => onInvite(true)}>
              New admin invite
            </Button>
          </div>
        </section>
        <Keys userId={user.id} />
        {!isOfService && <TokenList base={`${base}users/${user.id}`} own={false} />}
        <div className="border-t pt-4">
          <ConfirmButton
            label="Delete user"
            title="Delete user"
            description={`${user.username}, their keys and invites are removed and their tunnels drop at once.`}
            action="Delete user"
            onConfirm={async () => {
              await remove.mutateAsync(user.id);
              onClose();
            }}
          />
        </div>
      </SheetContent>
    </Sheet>
  );
}
