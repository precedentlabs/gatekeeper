import type { NodeProps } from "@xyflow/react";

import type { BlockNode } from "../store";
import { BlockFrame } from "./BlockFrame";
import { LabeledHandle } from "./LabeledHandle";

export function ProviderBlock({ data: { block }, selected }: NodeProps<BlockNode>) {
  return (
    <BlockFrame
      block={block}
      selected={selected}
      tone="bg-(--block-provider)/12 text-(--block-provider)"
    >
      <LabeledHandle type="target" label="users, groups" />
      <LabeledHandle type="source" label={block.settings.all_models ? "all models" : "models"} />
    </BlockFrame>
  );
}
