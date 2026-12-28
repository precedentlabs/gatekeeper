import { cn } from "@gatekeeper/shared/cn";
import { Handle, Position } from "@xyflow/react";

/** A connection point on the block's edge with its name inside; adapted from ui.reactflow.dev. */
export function LabeledHandle({ type, label }: { type: "source" | "target"; label: string }) {
  const source = type === "source";
  return (
    <div className={cn("relative px-3 text-micro text-muted", source && "ml-auto")}>
      <Handle type={type} position={source ? Position.Right : Position.Left} aria-label={label} />
      {label}
    </div>
  );
}
