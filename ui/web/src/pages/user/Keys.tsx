import { Badge } from "@gatekeeper/shared/components/badge";
import { Card } from "@gatekeeper/shared/components/card";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { formatDate, formatDateTime } from "@gatekeeper/shared/format";

import { Loaded } from "../../api/Loaded";
import { useMyKeys } from "../../api/me";

export function Keys() {
  const keys = useMyKeys();
  return (
    <Page title="Keys">
      <p className="max-w-[72ch] text-muted">
        The SSH keys that open a tunnel as you. An admin adds and removes them.
      </p>
      <Loaded query={keys}>
        {(list) => (
          <Card flush>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Name</TableHead>
                  <TableHead>Fingerprint</TableHead>
                  <TableHead>Access</TableHead>
                  <TableHead>Added</TableHead>
                  <TableHead>Last used</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {list.map((key) => (
                  <TableRow key={key.id}>
                    <TableCell className="font-medium">{key.name}</TableCell>
                    <TableCell>
                      <div className="flex items-center gap-1">
                        <code
                          className="max-w-[32ch] truncate font-mono text-label"
                          title={key.fingerprint}
                        >
                          {key.fingerprint}
                        </code>
                        <CopyButton
                          text={key.fingerprint}
                          label={`Copy fingerprint of ${key.name}`}
                        />
                      </div>
                    </TableCell>
                    <TableCell>
                      <Badge>{key.is_admin ? "Admin" : "Everyday"}</Badge>
                    </TableCell>
                    <TableCell>{formatDate(key.created_at)}</TableCell>
                    <TableCell>
                      {key.last_used_at === null ? (
                        <span className="text-muted">Never</span>
                      ) : (
                        formatDateTime(key.last_used_at)
                      )}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Card>
        )}
      </Loaded>
    </Page>
  );
}
