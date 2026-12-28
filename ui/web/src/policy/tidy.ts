import { Graph, layout } from "@dagrejs/dagre";

import { isSubject } from "./graph";
import { type Draft, sizeOf } from "./store";

const POINT = { width: 0, height: 0 };

/** Arranges the blocks in three columns with few crossing links. */
export function tidy(draft: Draft): Draft {
  const graph = new Graph()
    .setGraph({ rankdir: "LR", ranksep: 80, nodesep: 32 })
    .setDefaultEdgeLabel(() => ({}));
  for (const node of draft.nodes) graph.setNode(node.id, sizeOf(node));
  for (const { source, target } of draft.edges) graph.setEdge(source, target);
  // Invisible parents keep providers and models without a link in their own column.
  for (const { id, data } of draft.nodes) {
    if (isSubject(data.block) || draft.edges.some((edge) => edge.target === id)) continue;
    graph.setNode("subjects", POINT);
    if (data.block.kind === "model") {
      graph.setNode("providers", POINT).setEdge("subjects", "providers");
      graph.setEdge("providers", id);
    } else {
      graph.setEdge("subjects", id);
    }
  }
  layout(graph);
  return {
    ...draft,
    nodes: draft.nodes.map((node) => {
      const { x, y } = graph.node(node.id);
      const { width, height } = sizeOf(node);
      return {
        ...node,
        position: { x: Math.round(x - width / 2), y: Math.round(y - height / 2) },
      };
    }),
  };
}
