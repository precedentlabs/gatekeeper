import type { SeatInvite } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatCount, formatDate, formatDateTime } from "@gatekeeper/shared/format";

import { Loaded } from "../../../api/Loaded";
import { useCloseSeatInvite, useSeatInvites } from "../../../api/seats";
import { isOver } from "../../../end-date/EndDateField";

/** Why nobody else can join with a code, in the order the server refuses it; `null` while one can. */
function overOf({ closed_at, expires_at, access_ends_at, used, seats }: SeatInvite) {
  if (closed_at !== null) return "Closed";
  if (isOver(expires_at) || isOver(access_ends_at)) return "Expired";
  return used >= seats ? "Full" : null;
}

/** The seat codes and who joined with each. A code itself cannot be read again. */
export function SeatInvites({ groupName }: { groupName: Map<number, string> }) {
  const codes = useSeatInvites();
  const close = useCloseSeatInvite();

  const row = (code: SeatInvite) => {
    const over = overOf(code);
    const created = formatDateTime(code.created_at);
    return (
      <TableRow key={code.id}>
        <TableCell className="min-w-24 whitespace-normal">
          <p>{created}</p>
          {code.created_by !== null && (
            <p className="text-label wrap-anywhere text-muted">by {code.created_by}</p>
          )}
        </TableCell>
        <TableCell>
          <div className="flex flex-col items-start gap-1">
            {formatCount(code.used)} of {formatCount(code.seats)}
            {over && <Badge look="tag">{over}</Badge>}
          </div>
        </TableCell>
        <TableCell className="min-w-24 whitespace-normal">
          <p>{formatDate(code.expires_at)}</p>
          {code.access_ends_at !== null && (
            <p className="text-label text-muted">Access ends {formatDate(code.access_ends_at)}</p>
          )}
        </TableCell>
        <TableCell className="min-w-24 whitespace-normal">
          <div className="flex flex-wrap gap-1">
            {code.group_ids.map((id) => (
              <Badge key={id} className="wrap-anywhere whitespace-normal">{groupName.get(id)}</Badge>
            ))}
            {code.group_ids.length === 0 && <span className="text-muted">none</span>}
          </div>
        </TableCell>
        <TableCell className="min-w-36 whitespace-normal">
          {code.joined.length === 0 ? (
            <span className="text-muted">nobody yet</span>
          ) : (
            <ul className="max-h-32 overflow-y-auto">
              {code.joined.map(({ username, joined_at, deleted }) => (
                // A deleted user's name can be taken again.
                <li key={`${username} ${joined_at}`} className="wrap-anywhere">
                  {username}{" "}
                  <span className="text-label text-muted">
                    {formatDateTime(joined_at)}
                    {deleted && " · deleted"}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </TableCell>
        <TableCell numeric>
          {!over && (
            <ConfirmButton
              label="Close"
              name={`Close the seat code of ${created}`}
              title="Close seat code"
              description="Nobody else can join with it. Those who joined keep their accounts."
              action="Close seat code"
              onConfirm={() => close.mutateAsync(code.id)}
            />
          )}
        </TableCell>
      </TableRow>
    );
  };

  return (
    <Card flush>
      <CardHeader title="Seat codes" />
      <Loaded query={codes} flush>
        {(list) =>
          list.length === 0 ? (
            <p className="px-5 pb-3 text-muted">
              No seat codes yet. “Invite people” makes one for several people at once.
            </p>
          ) : (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Created</TableHead>
                  <TableHead>Seats used</TableHead>
                  <TableHead>Valid until</TableHead>
                  <TableHead>Groups</TableHead>
                  <TableHead>Joined</TableHead>
                  <TableHead>
                    <span className="sr-only">Actions</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>{list.map(row)}</TableBody>
            </Table>
          )
        }
      </Loaded>
    </Card>
  );
}
