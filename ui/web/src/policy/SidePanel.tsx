import type { Block, BlockSettings, Edge } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gatekeeper/shared/components/dropdown-menu";
import { Field } from "@gatekeeper/shared/components/field";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { Switch } from "@gatekeeper/shared/components/switch";
import { Plus, Trash2, TriangleAlert, X } from "lucide-react";
import type { RefObject } from "react";

import { LimitField } from "../limits/LimitField";
import { BlockIcon, SERVICE_MARK, ServiceMark } from "./blocks/BlockIcon";
import { type Catalog, describeTarget } from "./catalog";
import { QOS_NAMES } from "./describe";
import { type Graph, linkError } from "./graph";
import { WeekGrid } from "./WeekGrid";

/** The name, and for one of several blocks of a provider also who uses it; `global` of the catalog. */
function nameIn(graph: Graph, block: Block, catalog: Catalog) {
  const { name, global } = describeTarget(block, catalog);
  if (block.kind !== "provider") return { name, global };
  const twins = graph.blocks.filter(
    (b) => b.kind === "provider" && b.provider_id === block.provider_id,
  );
  if (twins.length === 1) return { name, global };
  const users = graph.edges
    .filter((edge) => edge.to === block.id)
    .flatMap((edge) => graph.blocks.filter((b) => b.id === edge.from))
    .map((subject) => describeTarget(subject, catalog).name);
  const usedBy = users.length > 0 ? `used by ${users.join(", ")}` : "not used";
  return { name: `${name} (${usedBy})`, global };
}

type SidePanelProps = {
  block: Block;
  graph: Graph;
  catalog: Catalog;
  timezone: string;
  /** What is missing for the block to grant anything. */
  missing: string | undefined;
  /** Set to the element around the fields of the token limits. */
  tokenLimits: RefObject<HTMLDivElement | null>;
  onSettings: (settings: Partial<BlockSettings>) => void;
  onLink: (link: Edge) => void;
  onUnlink: (link: Edge) => void;
  onRemove: () => void;
  onClose: () => void;
};

/** All settings and links of one block, so that everything also works without dragging. */
export function SidePanel({
  block,
  graph,
  catalog,
  timezone,
  missing,
  tokenLimits,
  onSettings,
  onLink,
  onUnlink,
  onRemove,
  onClose,
}: SidePanelProps) {
  const { id, settings } = block;
  const { name, detail, global } = describeTarget(block, catalog);

  const links = graph.edges.flatMap((link) => {
    const other = link.from === id ? link.to : link.to === id ? link.from : null;
    return graph.blocks.filter((b) => b.id === other).map((b) => ({ link, other: b }));
  });
  const possible = graph.blocks.flatMap((other) =>
    [
      { from: id, to: other.id },
      { from: other.id, to: id },
    ]
      .filter((link) => linkError(graph, link, catalog) === null)
      .map((link) => ({ link, other })),
  );

  return (
    <aside
      aria-label={`Settings of ${name}`}
      className="nokey flex w-88 shrink-0 flex-col gap-4 overflow-y-auto border-l p-4 max-md:w-full max-md:border-t max-md:border-l-0"
    >
      <header className="flex items-start gap-2.5">
        <BlockIcon kind={block.kind} className="mt-0.5 size-4.5 text-muted" />
        <div className="min-w-0 flex-1">
          <h2 className="text-title font-semibold break-words">{name}</h2>
          <p className="text-label text-muted">{detail}</p>
          {global && <ServiceMark className="block" />}
        </div>
        <Button variant="ghost" size="icon" aria-label="Close settings" onClick={onClose}>
          <X />
        </Button>
      </header>

      {missing && (
        <p className="flex gap-2 rounded-md border border-warning/35 bg-warning/8 px-3 py-2 text-label">
          <TriangleAlert className="mt-px size-3.5 text-warning" />
          <span>
            <span className="font-medium text-warning">Grants nothing.</span> {missing}
          </span>
        </p>
      )}

      {block.kind === "provider" && (
        <label className="flex items-start gap-3">
          <Switch
            checked={settings.all_models}
            onCheckedChange={(all_models) => onSettings({ all_models })}
          />
          <span>
            <span className="font-medium">All models</span>
            <span className="block text-label text-muted">
              Every published model of this provider, also ones added later. A linked model keeps
              its own limits.
            </span>
          </span>
        </label>
      )}
      {block.kind === "group" && (
        <Field
          label="Count limits"
          help={
            settings.counting === "shared"
              ? "All members together use up one set of limits."
              : "Each member has the full limits."
          }
        >
          {(control) => (
            <Select
              value={settings.counting}
              onValueChange={(counting: BlockSettings["counting"]) => onSettings({ counting })}
            >
              <SelectTrigger className="w-full" {...control}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="per_member">Per member</SelectItem>
                <SelectItem value="shared">Shared by the group</SelectItem>
              </SelectContent>
            </Select>
          )}
        </Field>
      )}

      <LimitField
        label="Requests per minute"
        unit="count"
        inherit
        value={settings.rpm}
        initial={60}
        onChange={(rpm) => onSettings({ rpm })}
      />
      <LimitField
        label="Running at once"
        unit="count"
        inherit
        value={settings.concurrency}
        initial={4}
        onChange={(concurrency) => onSettings({ concurrency })}
      />
      <LimitField
        label="Budget per month (USD)"
        unit="usd"
        inherit
        value={settings.budget}
        initial={100_000_000}
        onChange={(budget) => onSettings({ budget })}
      />
      <div ref={tokenLimits} className="flex flex-col gap-4">
        <LimitField
          label="Input tokens per month"
          unit="tokens"
          inherit
          value={settings.tokens_in}
          initial={10_000_000}
          onChange={(tokens_in) => onSettings({ tokens_in })}
        />
        <LimitField
          label="Output tokens per month"
          unit="tokens"
          inherit
          value={settings.tokens_out}
          initial={1_000_000}
          onChange={(tokens_out) => onSettings({ tokens_out })}
        />
      </div>
      <p className="text-label text-muted">A monthly limit set in mid-month counts from now on.</p>
      <Field label="Priority class" help="Who goes first when all endpoints are full.">
        {(control) => (
          <Select
            value={settings.qos ?? "inherit"}
            onValueChange={(qos: keyof typeof QOS_NAMES | "inherit") =>
              onSettings({ qos: qos === "inherit" ? null : qos })
            }
          >
            <SelectTrigger className="w-full" {...control}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="inherit">Inherit</SelectItem>
              {Object.entries(QOS_NAMES).map(([qos, label]) => (
                <SelectItem key={qos} value={qos}>
                  {label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </Field>
      <Field label="Time windows">
        {(control) => (
          <Select
            value={Array.isArray(settings.windows) ? "value" : (settings.windows ?? "inherit")}
            onValueChange={(mode) =>
              onSettings({ windows: mode === "inherit" ? null : mode === "any" ? mode : [] })
            }
          >
            <SelectTrigger className="w-full" {...control}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="inherit">Inherit</SelectItem>
              <SelectItem value="any">Unlimited</SelectItem>
              <SelectItem value="value">Only at these times</SelectItem>
            </SelectContent>
          </Select>
        )}
      </Field>
      {Array.isArray(settings.windows) && (
        <WeekGrid
          defaultValue={settings.windows}
          timezone={timezone}
          onChange={(windows) => onSettings({ windows })}
        />
      )}
      <p className="text-label text-muted">
        The value nearest the model wins. Where no block sets one, there is no limit and the
        priority class is normal.
      </p>

      <section className="flex flex-col gap-1.5 border-t pt-4">
        <div className="flex min-h-7 items-center">
          <h3 className="text-label font-medium text-muted">Links</h3>
          {possible.length > 0 && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="small" className="ml-auto">
                  <Plus />
                  Add link
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent className="max-h-72 max-w-80">
                {possible.map(({ link, other }) => {
                  const { name, global } = nameIn(graph, other, catalog);
                  return (
                    <DropdownMenuItem key={other.id} onSelect={() => onLink(link)}>
                      <BlockIcon kind={other.kind} />
                      <span className="truncate">{name}</span>
                      {global && <ServiceMark className="ml-auto shrink-0" />}
                    </DropdownMenuItem>
                  );
                })}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
        {links.length === 0 && <p className="text-muted">Not linked.</p>}
        <ul>
          {links.map(({ link, other }) => {
            const { name, global } = nameIn(graph, other, catalog);
            return (
              <li key={other.id} className="flex items-center gap-2 py-0.5">
                <BlockIcon kind={other.kind} className="size-3.5 text-muted" />
                <span className="min-w-0 truncate">{name}</span>
                {global && <ServiceMark className="shrink-0" />}
                <Button
                  variant="ghost"
                  size="icon"
                  className="ml-auto"
                  aria-label={`Remove link to ${name}${global ? ` ${SERVICE_MARK}` : ""}`}
                  onClick={() => onUnlink(link)}
                >
                  <X />
                </Button>
              </li>
            );
          })}
        </ul>
      </section>

      <Button className="mt-auto shrink-0 self-start" onClick={onRemove}>
        <Trash2 />
        Remove from canvas
      </Button>
    </aside>
  );
}
