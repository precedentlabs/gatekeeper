import type { NodeProps } from "@xyflow/react";

import type { BlockNode } from "../store";
import { BlockFrame } from "./BlockFrame";
import { LabeledHandle } from "./LabeledHandle";

export function SubjectBlock({ data: { block }, selected }: NodeProps<BlockNode>) {
  return (
    <BlockFrame
      block={block}
      selected={selected}
      tone="bg-(--block-subject)/12 text-(--block-subject)"
    >
      {block.kind === "group" && block.settings.counting === "shared" && (
        <span className="px-3 text-micro text-muted">limits shared</span>
      )}
      <LabeledHandle type="source" label="providers" />
    </BlockFrame>
  );
}
