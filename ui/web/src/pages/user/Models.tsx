import type { LimitUse, MyModel } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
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

import { Loaded } from "../../api/Loaded";
import { useMyModels } from "../../api/me";
import { useTokens } from "../../api/tokens";
import { QOS_NAMES } from "../../policy/describe";
import { TokenList } from "../../tokens/TokenList";
import { limitView, windowText } from "./limits";

const FILL = { neutral: "bg-accent", warning: "bg-warning", danger: "bg-danger" };
const INK = { neutral: "", warning: "text-warning", danger: "text-danger" };

function Limit({ use }: { use: LimitUse | null }) {
  const { text, filled, tone } = limitView(use);
  if (filled === null) return <span className="text-muted">{text}</span>;
  return (
    <div className="inline-flex flex-col items-end gap-1">
      <span className={INK[tone]}>{text}</span>
      <span aria-hidden className="h-1.5 w-24 overflow-hidden rounded-bar bg-hairline">
        <span className={cn("block h-full", FILL[tone])} style={{ width: `${filled * 100}%` }} />
      </span>
    </div>
  );
}

function ModelCard({ model }: { model: MyModel }) {
  return (
    <Card flush>
      <CardHeader title={model.display_name || model.public_name} qualifier={model.provider}>
        <code className="font-mono text-label">{model.public_name}</code>
        <CopyButton text={model.public_name} label={`Copy ${model.public_name}`} />
      </CardHeader>
      {model.description && <p className="-mt-2 mb-3.5 px-5 text-muted">{model.description}</p>}
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>Policy</TableHead>
            <TableHead numeric>Requests in the last minute</TableHead>
            <TableHead numeric>Running now</TableHead>
            <TableHead>Time window</TableHead>
            <TableHead>QoS class</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {/* A policy has a path per group of the user, so its name does not identify the row. */}
          {model.paths.map((path, i) => (
            <TableRow key={i}>
              <TableCell>{path.policy}</TableCell>
              <TableCell numeric>
                <Limit use={path.rpm} />
              </TableCell>
              <TableCell numeric>
                <Limit use={path.concurrency} />
              </TableCell>
              <TableCell>
                <Badge look="tag" tone={path.open_now ? "success" : "warning"}>
                  {windowText(path)}
                </Badge>
              </TableCell>
              <TableCell>
                <Badge>{QOS_NAMES[path.qos]}</Badge>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Card>
  );
}

export function Models() {
  const models = useMyModels();
  // The same query as the list's; undefined while it is not known which tokens are missing.
  const tokenMissing = useTokens("me").data?.some((token) => token.set_at === null);
  const nothing =
    tokenMissing === false
      ? "No policy gives you access to a model yet. Ask an admin."
      : `No model can be used yet.${tokenMissing ? " Set the token above." : ""}`;
  return (
    <Page title="Models">
      <TokenList base="me" own />
      <Loaded query={models}>
        {(list) =>
          list.length === 0 ? (
            <Card>
              <p className="py-8 text-center text-muted">{nothing}</p>
            </Card>
          ) : (
            <>
              <p className="max-w-[72ch] text-muted">
                Where a model has several policies, the first one that admits a request is used.
              </p>
              {list.map((model) => (
                <ModelCard key={model.id} model={model} />
              ))}
            </>
          )
        }
      </Loaded>
    </Page>
  );
}
