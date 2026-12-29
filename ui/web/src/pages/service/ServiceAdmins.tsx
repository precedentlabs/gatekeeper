import { Loaded } from "../../api/Loaded";
import { useUsers } from "../../api/users";
import { UserTable } from "../admin/Users";

/** The users of the service are its admins. */
export function ServiceAdmins() {
  const users = useUsers();
  return <Loaded query={users}>{(list) => <UserTable users={list} groups={[]} />}</Loaded>;
}
