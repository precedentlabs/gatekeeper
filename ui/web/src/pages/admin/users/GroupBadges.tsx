import { Badge } from "@gatekeeper/shared/components/badge";

type GroupBadgesProps = {
  ids: number[];
  /** The names of all groups by id. */
  names: ReadonlyMap<number, string>;
  /** What stands there without a group. */
  empty?: string;
};

export const GroupBadges = ({ ids, names, empty }: GroupBadgesProps) => (
  <div className="flex flex-wrap gap-1">
    {ids.map((id) => (
      <Badge key={id} className="wrap-anywhere whitespace-normal">
        {names.get(id)}
      </Badge>
    ))}
    {ids.length === 0 && empty && <span className="text-muted">{empty}</span>}
  </div>
);
