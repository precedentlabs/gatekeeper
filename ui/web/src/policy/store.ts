/** The policy being edited: its canvas form, the edits, and how far it is from the saved one. */
import type { Block, BlockSettings, BlockTarget, Edge, Policy } from "@gatekeeper/shared/api";
import type { Edge as FlowEdge, Node, XYPosition } from "@xyflow/react";
import { useMemo, useState } from "react";

import type { LimitName } from "../limits/names";
import type { Catalog } from "./catalog";
import { INHERIT_ALL } from "./describe";
import { type Graph, autoLink, isSubject } from "./graph";

/** The position of `block` is the one it was loaded with; the node has the current one. */
export type BlockNode = Node<
  { block: Block; refused?: Partial<Record<LimitName, string | undefined>> },
  "subject" | "provider" | "model"
>;

export type Draft = Pick<Policy, "name" | "timezone" | "enabled"> & {
  nodes: BlockNode[];
  edges: FlowEdge[];
};

/** The id of the element a block's name is in. */
export const titleId = (blockId: string) => `block-${blockId}`;

const toNode = (block: Block): BlockNode => ({
  id: block.id,
  type: isSubject(block) ? "subject" : block.kind,
  position: { x: block.x, y: block.y },
  data: { block },
  domAttributes: { "aria-labelledby": titleId(block.id) },
});

const toFlowEdge = ({ from, to }: Edge): FlowEdge => ({
  id: `${from}/${to}`,
  source: from,
  target: to,
  domAttributes: { "aria-labelledby": `${titleId(from)} ${titleId(to)}` },
});

export const openDraft = ({ name, timezone, enabled, blocks, edges }: Policy): Draft => ({
  name,
  timezone,
  enabled,
  nodes: blocks.map(toNode),
  edges: edges.map(toFlowEdge),
});

export const graphOf = ({ nodes, edges }: Pick<Draft, "nodes" | "edges">): Graph => ({
  blocks: nodes.map(({ data, position }) => ({ ...data.block, ...position })),
  edges: edges.map(({ source, target }) => ({ from: source, to: target })),
});

/** What a save of the draft over `base` sends. */
export const toPolicy = (draft: Draft, base: Policy): Policy => ({
  ...base,
  name: draft.name.trim(),
  timezone: draft.timezone,
  enabled: draft.enabled,
  ...graphOf(draft),
});

/** A random UUID. `crypto.randomUUID` is missing on plain HTTP under any name but a loopback one. */
export const newBlockId = () =>
  "10000000-1000-4000-8000-100000000000".replace(/[018]/g, (digit) => {
    const random = crypto.getRandomValues(new Uint8Array(1))[0]!;
    // The 8 is the variant digit and has only two random bits.
    return (Number(digit) ^ (random & (digit === "8" ? 3 : 15))).toString(16);
  });

/** `id` is from `newBlockId`. */
export function addBlock(
  draft: Draft,
  id: string,
  target: BlockTarget,
  { x, y }: XYPosition,
  catalog: Catalog,
): Draft {
  const block: Block = { id, ...target, settings: INHERIT_ALL, x, y };
  const link = autoLink(graphOf(draft), block, catalog);
  return {
    ...draft,
    nodes: [...draft.nodes, toNode(block)],
    edges: link ? [...draft.edges, toFlowEdge(link)] : draft.edges,
  };
}

export const removeBlock = (draft: Draft, id: string): Draft => ({
  ...draft,
  nodes: draft.nodes.filter((node) => node.id !== id),
  edges: draft.edges.filter((edge) => edge.source !== id && edge.target !== id),
});

export const addLink = (draft: Draft, link: Edge): Draft => ({
  ...draft,
  edges: [...draft.edges, toFlowEdge(link)],
});

export const removeLink = (draft: Draft, { from, to }: Edge): Draft => ({
  ...draft,
  edges: draft.edges.filter((edge) => edge.source !== from || edge.target !== to),
});

export const changeSettings = (
  draft: Draft,
  id: string,
  settings: Partial<BlockSettings>,
  refused?: Partial<Record<LimitName, string | undefined>>,
): Draft => ({
  ...draft,
  nodes: draft.nodes.map((node) => {
    if (node.id !== id) return node;
    const { block } = node.data;
    return {
      ...node,
      data: {
        block: { ...block, settings: { ...block.settings, ...settings } },
        refused: { ...node.data.refused, ...refused },
      },
    };
  }),
});

/** Selects only this block, or nothing. */
export const select = (draft: Draft, id: string | null): Draft => ({
  ...draft,
  nodes: draft.nodes.map((node) => ({ ...node, selected: node.id === id })),
  edges: draft.edges.map((edge) => ({ ...edge, selected: false })),
});

/** Distance between the left edges of two columns, and between two blocks of a column. */
const COLUMN = 320;
const GAP = 32;
/** Used until a block has been measured. */
export const BLOCK_SIZE = { width: 240, height: 194 };

export const sizeOf = ({ measured }: BlockNode) => ({
  width: measured?.width ?? BLOCK_SIZE.width,
  height: measured?.height ?? BLOCK_SIZE.height,
});

const columnOf = (target: BlockTarget) =>
  isSubject(target) ? 0 : target.kind === "provider" ? 1 : 2;

/** Below the lowest block of the column that `target` belongs to. */
export function freePosition({ nodes }: Draft, target: BlockTarget): XYPosition {
  const column = columnOf(target);
  const peers = nodes.filter(({ data }) => columnOf(data.block) === column);
  if (peers.length > 0) {
    return {
      x: Math.min(...peers.map((node) => node.position.x)),
      y: Math.max(...peers.map((node) => node.position.y + sizeOf(node).height)) + GAP,
    };
  }
  const [first] = nodes;
  if (!first) return { x: 0, y: 0 };
  return {
    x: first.position.x + (column - columnOf(first.data.block)) * COLUMN,
    y: Math.min(...nodes.map((node) => node.position.y)),
  };
}

const compare = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

const sortKeys = (_: string, value: unknown) =>
  value !== null && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => compare(a, b)))
    : value;

/** Equal for policies with the same content, in whatever order the server lists it. */
function contentOf({ name, timezone, enabled, blocks, edges }: Policy): string {
  const content = {
    name,
    timezone,
    enabled,
    blocks: blocks.toSorted((a, b) => compare(a.id, b.id)),
    edges: edges.toSorted((a, b) => compare(a.from + a.to, b.from + b.to)),
  };
  return JSON.stringify(content, sortKeys);
}

const hasSameGraph = (a: Draft, b: Draft) =>
  a.nodes.length === b.nodes.length &&
  a.edges.length === b.edges.length &&
  a.nodes.every((node, i) => node.data.block === b.nodes[i]!.data.block) &&
  a.edges.every((edge, i) => edge.id === b.edges[i]!.id);

/**
 * The blocks and links of the draft for the graph rules. Moving or selecting a block keeps the same
 * object, so that only this block is redrawn; the positions in it are out of date.
 */
export function useGraph(draft: Draft): Graph {
  const [source, setSource] = useState(draft);
  if (!hasSameGraph(source, draft)) setSource(draft);
  return useMemo(() => graphOf(source), [source]);
}

/** Local edits of `saved`, which may change on the server at any time. */
export function useDraft(saved: Policy) {
  const [base, setBase] = useState(saved);
  const [draft, edit] = useState(() => openDraft(saved));
  const content = useMemo(() => contentOf(toPolicy(draft, base)), [draft, base]);
  const baseContent = useMemo(() => contentOf(base), [base]);
  const refused = draft.nodes.find(({ data }) =>
    Object.values(data.refused ?? {}).some((text) => text !== undefined),
  )?.id;
  const dirty = content !== baseContent || refused !== undefined;

  function load(policy: Policy) {
    setBase(policy);
    edit(openDraft(policy));
  }

  // Someone else saved and there is nothing here to lose.
  if (!dirty && saved.version > base.version) load(saved);

  return {
    base,
    draft,
    dirty,
    /** The first block with a refused limit text, if any. */
    refused,
    /** Changes with every edit, but not with selection. */
    content,
    edit,
    /** Drops the local edits. */
    load,
    /** The draft was stored as `policy`; edits made since then stay. */
    setBase,
  };
}
