import type { Group } from "@gatekeeper/shared/api";
import { CheckList } from "@gatekeeper/shared/components/check-list";

type GroupCheckListProps = {
  groups: Group[];
  selected: number[];
  onChange: (ids: number[]) => void;
  help?: string;
};

/** The groups a user is in, or will be in. */
export const GroupCheckList = ({ groups, ...choice }: GroupCheckListProps) => (
  <CheckList
    legend="Groups"
    items={groups.map(({ id, name }) => ({ id, label: name }))}
    empty="There are no groups yet."
    {...choice}
  />
);
