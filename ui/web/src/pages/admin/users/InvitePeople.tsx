import type { Group, InviteCreated } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { Dialog, DialogContent, DialogTitle } from "@gatekeeper/shared/components/dialog";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { formatCount, formatDateTime } from "@gatekeeper/shared/format";
import { useId, useState } from "react";

import { useCreateSeatInvite } from "../../../api/seats";
import { dateInput, midnight } from "../../../api/usage";
import { EndDateField, endsAt, isOver } from "../../../end-date/EndDateField";
import { WholeNumberField } from "../../../limits/WholeNumberField";
import { InviteText, InviteTextDialog } from "./InviteDialog";

/** A new seat code, which only now can be read, and how many it lets join. */
export type SeatCode = InviteCreated & { seats: number };

/** The date input's value `days` from today. */
const inDays = (days: number) => dateInput.format(midnight(new Date(), days));

function SeatForm({
  groups,
  onCreated,
  onClose,
}: {
  groups: Group[];
  onCreated: (code: SeatCode) => void;
  onClose: () => void;
}) {
  const create = useCreateSeatInvite();
  const [seats, setSeats] = useState("10");
  const [validUntil, setValidUntil] = useState(() => inDays(7));
  const [accessEnds, setAccessEnds] = useState<string>();
  const [groupIds, setGroupIds] = useState<number[]>([]);
  const expiry = endsAt(null, validUntil);
  const accessEndsAt = endsAt(null, accessEnds);
  // Nobody can join once the access that the code gives has ended. An access end that has passed
  // does not shorten the code: the server refuses it and says so.
  const until =
    expiry === null || accessEndsAt === null || isOver(accessEndsAt)
      ? expiry
      : Math.min(expiry, accessEndsAt);

  return (
    <FormDialog
      title="Several people (seats)"
      description="One code for all of them. Each person who joins with it gets an account of their own."
      action="Create seat code"
      onClose={onClose}
      onSubmit={async () => {
        const count = Number(seats);
        const created = await create.mutateAsync({
          seats: count,
          // The input for `expiry` is required.
          expires_at: until!,
          access_ends_at: accessEndsAt,
          group_ids: groupIds,
        });
        onCreated({ ...created, seats: count });
      }}
    >
      <WholeNumberField
        label="How many people"
        help="Each person takes one seat."
        min={1}
        max={1000}
        value={seats}
        onChange={setSeats}
      />
      <Field
        label="Valid until"
        help={until === null ? undefined : `People can join until ${formatDateTime(until)}.`}
      >
        {(control) => (
          <Input
            {...control}
            type="date"
            required
            min={inDays(0)}
            max={inDays(365)}
            className="w-40"
            value={validUntil}
            onChange={(event) => setValidUntil(event.target.value)}
          />
        )}
      </Field>
      <EndDateField stored={null} day={accessEnds} onChange={setAccessEnds} />
      <CheckList
        legend="Groups"
        items={groups.map((group) => ({ id: group.id, label: group.name }))}
        selected={groupIds}
        onChange={setGroupIds}
        empty="There are no groups yet."
        help={
          groupIds.length === 0
            ? "Groups decide which models people may use. Without a group they can use no model until you add them to one or to a policy."
            : "Groups decide which models people may use."
        }
      />
    </FormDialog>
  );
}

function Choice({ label, help, onClick }: { label: string; help: string; onClick: () => void }) {
  const id = useId();
  return (
    <Button
      aria-labelledby={`${id}-label`}
      aria-describedby={`${id}-help`}
      className="h-auto flex-col items-start gap-0.5 py-3 text-left whitespace-normal"
      onClick={onClick}
    >
      <span id={`${id}-label`}>{label}</span>
      <span id={`${id}-help`} className="text-label font-normal text-muted">
        {help}
      </span>
    </Button>
  );
}

type InvitePeopleProps = {
  groups: Group[];
  onOnePerson: () => void;
  onSeatCode: (code: SeatCode) => void;
  onClose: () => void;
};

/** Asks whether one person or several are invited, and creates the seat code for several. */
export function InvitePeople({ groups, onOnePerson, onSeatCode, onClose }: InvitePeopleProps) {
  const [several, setSeveral] = useState(false);
  if (several) return <SeatForm groups={groups} onCreated={onSeatCode} onClose={onClose} />;
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      {/* The second click of a double click must not close what the first one opened. */}
      <DialogContent
        aria-describedby={undefined}
        onInteractOutside={(event) => event.preventDefault()}
      >
        <DialogTitle>Invite people</DialogTitle>
        <Choice
          label="One person"
          help="You create their account and send them an invite."
          onClick={onOnePerson}
        />
        <Choice
          label="Several people (seats)"
          help="One code for a course or a team. Each person creates their own account with it."
          onClick={() => setSeveral(true)}
        />
      </DialogContent>
    </Dialog>
  );
}

export function SeatCodeDialog({ code, onClose }: { code: SeatCode; onClose: () => void }) {
  return (
    <InviteTextDialog title="Seat code" onClose={onClose}>
      <InviteText
        invite={code}
        uses={code.seats === 1 ? "Works for one person" : `Works for ${formatCount(code.seats)} people`}
      />
      <p className="text-label text-muted">
        If it gets lost, close it under Seat codes and create a new one.
      </p>
    </InviteTextDialog>
  );
}
