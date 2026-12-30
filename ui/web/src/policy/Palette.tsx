import type { BlockTarget } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@gatekeeper/shared/components/command";
import { ChevronRight } from "lucide-react";
import { type ReactNode, memo, useState } from "react";

import { BlockIcon, ServiceMark } from "./blocks/BlockIcon";
import { type Catalog, grantableModels } from "./catalog";
import { type Graph, addError } from "./graph";

/** The drag data type of a palette item: a `BlockTarget` as JSON. */
export const TARGET_TYPE = "application/x-gatekeeper-target";

type PaletteProps = {
  graph: Graph;
  catalog: Catalog;
  /** Click or Enter; dragging ends in the canvas instead. */
  onAdd: (target: BlockTarget) => void;
  className: string | undefined;
};

/** Everything a block can stand for, to drag or click onto the canvas. */
export const Palette = memo(function Palette({ graph, catalog, onAdd, className }: PaletteProps) {
  const [search, setSearch] = useState("");
  const [collapsed, setCollapsed] = useState<ReadonlySet<number>>(new Set());
  const wanted = search.trim().toLowerCase();
  const matches = (...texts: string[]) => texts.some((text) => text.toLowerCase().includes(wanted));

  const users = [...catalog.users.values()].filter((u) => matches(u.username, u.display_name));
  const groups = [...catalog.groups.values()].filter((g) => matches(g.name));
  const providers = [...catalog.providers.values()].flatMap((provider) => {
    if (provider.withheld) return [];
    const models = grantableModels(catalog, provider.id);
    if (matches(provider.name)) return [{ provider, models }];
    const found = models.filter((m) => matches(m.public_name, m.display_name));
    return found.length > 0 ? [{ provider, models: found }] : [];
  });

  function toggle(id: number) {
    const next = new Set(collapsed);
    if (!next.delete(id)) next.add(id);
    setCollapsed(next);
  }

  const item = (
    key: string,
    target: BlockTarget,
    name: string,
    global?: true,
    chevron?: ReactNode,
  ) => {
    const reason = addError(graph, target, catalog);
    return (
      <CommandItem
        key={key}
        value={key}
        disabled={reason !== null}
        title={reason ?? undefined}
        draggable={reason === null}
        onDragStart={(event) => {
          event.dataTransfer.setData(TARGET_TYPE, JSON.stringify(target));
          event.dataTransfer.effectAllowed = "copy";
        }}
        onSelect={() => onAdd(target)}
        className={cn(
          "data-[disabled=false]:cursor-grab",
          // The keyboard position shows only while the palette has the focus.
          "not-group-focus-within/palette:data-[selected=true]:not-hover:bg-transparent",
          target.kind === "model" && "pl-8",
        )}
      >
        {chevron}
        <BlockIcon kind={target.kind} />
        <span className="min-w-0">
          <span className="block truncate">{name}</span>
          {global && <ServiceMark className="block" />}
        </span>
      </CommandItem>
    );
  };

  return (
    <Command
      shouldFilter={false}
      label="Search users, groups, providers and models"
      className={cn(
        "group/palette nokey w-56 shrink-0 border-r p-3 max-md:h-56 max-md:w-full max-md:border-r-0 max-md:border-b",
        className,
      )}
    >
      <CommandInput
        value={search}
        onValueChange={setSearch}
        placeholder="Search"
      />
      <CommandList className="flex-1">
        <CommandEmpty>Nothing found.</CommandEmpty>
        {users.length > 0 && (
          <CommandGroup heading="Users">
            {users.map((user) =>
              item(
                `user/${user.id}`,
                { kind: "user", user_id: user.id },
                user.display_name || user.username,
              ),
            )}
          </CommandGroup>
        )}
        {groups.length > 0 && (
          <CommandGroup heading="Groups">
            {groups.map((group) =>
              item(`group/${group.id}`, { kind: "group", group_id: group.id }, group.name),
            )}
          </CommandGroup>
        )}
        {providers.length > 0 && (
          <CommandGroup heading="Providers and models">
            {providers.flatMap(({ provider, models }) => {
              const open = wanted !== "" || !collapsed.has(provider.id);
              return [
                item(
                  `provider/${provider.id}`,
                  { kind: "provider", provider_id: provider.id },
                  provider.name,
                  provider.global,
                  <span
                    aria-hidden
                    className="-m-1 cursor-pointer p-1"
                    onClick={(event) => {
                      event.stopPropagation();
                      toggle(provider.id);
                    }}
                  >
                    <ChevronRight className={cn("transition-transform", open && "rotate-90")} />
                  </span>,
                ),
                ...(open ? models : []).map((model) =>
                  item(
                    `model/${model.id}`,
                    { kind: "model", model_id: model.id },
                    model.public_name,
                    model.global,
                  ),
                ),
              ];
            })}
          </CommandGroup>
        )}
      </CommandList>
      <p className="pt-2 text-label text-muted">Drag onto the canvas, or click to add.</p>
    </Command>
  );
});
