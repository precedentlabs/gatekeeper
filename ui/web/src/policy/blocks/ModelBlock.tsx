import type { NodeProps } from "@xyflow/react";

import type { BlockNode } from "../store";
import { BlockFrame } from "./BlockFrame";
import { LabeledHandle } from "./LabeledHandle";

export function ModelBlock({ data: { block }, selected }: NodeProps<BlockNode>) {
  return (
    <BlockFrame
      block={block}
      selected={selected}
      tone="bg-(--block-model)/14 text-(--block-model)"
    >
      <LabeledHandle type="target" label="provider" />
    </BlockFrame>
  );
}
