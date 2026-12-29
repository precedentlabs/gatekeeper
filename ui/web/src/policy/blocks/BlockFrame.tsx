import type { Block } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { TriangleAlert } from "lucide-react";
import type { ReactNode } from "react";

import { describeTarget } from "../catalog";
import { describeSettings } from "../describe";
import { titleId } from "../store";
import { BlockIcon } from "./BlockIcon";
import { useCanvas } from "./context";

type BlockFrameProps = {
  block: Block;
  selected: boolean;
  /** Header tint and icon colour. */
  tone: string;
  /** The labelled handles. */
  children: ReactNode;
};

/** The look all blocks share; adapted from `base-node` and `node-status-indicator` of ui.reactflow.dev. */
export function BlockFrame({ block, selected, tone, children }: BlockFrameProps) {
  const { catalog, inert, linkable, refused } = useCanvas();
  const { name, detail } = describeTarget(block, catalog);
  const grantsNothing = inert.has(block.id);
  const isRefused = refused === block.id;
  return (
    <div
      className={cn(
        "w-60 rounded-xl border border-hairline-strong bg-surface outline-2 outline-transparent transition-[opacity,outline-color,border-color]",
        grantsNothing && "border-dashed border-warning/70",
        selected && "border-solid border-accent outline-accent/30",
        isRefused && "border-solid border-danger outline-danger/40",
        linkable && !linkable.has(block.id) && "opacity-35",
      )}
    >
      <header className={cn("flex items-center gap-2.5 rounded-t-[9px] px-3 py-2", tone)}>
        <BlockIcon kind={block.kind} className="size-4.5" />
        <div id={titleId(block.id)} className="min-w-0">
          <p title={name} className="truncate font-semibold text-text">
            {name}
          </p>
          <p className="truncate text-micro text-text/75">{detail}</p>
        </div>
      </header>
      <div className="flex border-t border-hairline-faint py-1.5">{children}</div>
      <dl className="flex flex-col gap-0.5 border-t border-hairline-faint px-3 py-2 text-label">
        {describeSettings(block.settings).map(([label, value]) => (
          <div key={label} className="flex justify-between gap-3">
            <dt className="shrink-0 text-muted">{label}</dt>
            <dd className={cn("truncate", value === null ? "text-muted" : "font-medium")}>
              {value ?? "inherits"}
            </dd>
          </div>
        ))}
      </dl>
      {(grantsNothing || isRefused) && (
        <p
          className={cn(
            "flex items-center gap-1.5 rounded-b-[9px] px-3 py-1.5 text-micro font-medium",
            isRefused ? "bg-danger/10 text-danger" : "bg-warning/10 text-warning",
          )}
        >
          <TriangleAlert className="size-3" />
          {isRefused ? "refused by the server" : "grants nothing"}
        </p>
      )}
    </div>
  );
}
