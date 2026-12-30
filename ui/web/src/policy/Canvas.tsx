import "@xyflow/react/base.css";
import "./flow.css";

import type { BlockTarget, Edge } from "@gatekeeper/shared/api";
import { toast } from "@gatekeeper/shared/components/toast";
import {
  Background,
  type Connection,
  Controls,
  type Edge as FlowEdge,
  type OnConnectStartParams,
  ReactFlow,
  useReactFlow,
} from "@xyflow/react";
import { type DragEvent, useEffect, useMemo, useRef, useState } from "react";

import { ModelBlock } from "./blocks/ModelBlock";
import { ProviderBlock } from "./blocks/ProviderBlock";
import { SubjectBlock } from "./blocks/SubjectBlock";
import { CanvasContext } from "./blocks/context";
import type { Catalog } from "./catalog";
import { type Graph, linkError } from "./graph";
import { TARGET_TYPE } from "./Palette";
import {
  BLOCK_SIZE,
  type BlockNode,
  type Draft,
  addBlock,
  addLink,
  newBlockId,
  sizeOf,
} from "./store";

const nodeTypes = { subject: SubjectBlock, provider: ProviderBlock, model: ModelBlock };

/** Free space around the blocks, in pixels. */
const MARGIN = 24;

/** Height of the zoom buttons at the bottom, which blocks should not end up under. */
const CONTROLS = 40;

export const FIT_VIEW = {
  padding: { x: MARGIN, top: MARGIN, bottom: MARGIN + CONTROLS },
  maxZoom: 1,
};

const DELETE_KEYS = ["Delete", "Backspace"];

const toEdge = ({ source, target }: Connection | FlowEdge): Edge => ({ from: source, to: target });

/** How far to move a span that starts at `start` so that it is inside a view of `space`. */
function shift(start: number, size: number, space: number): number {
  if (start < MARGIN) return MARGIN - start;
  return start + size > space - MARGIN ? Math.max(MARGIN - start, space - MARGIN - size - start) : 0;
}

type CanvasProps = {
  draft: Draft;
  graph: Graph;
  catalog: Catalog;
  inert: ReadonlyMap<string, string>;
  idle: ReadonlyMap<string, ReadonlySet<string>>;
  onTokenLimits: (blockId: string) => void;
  refused: string | undefined;
  /** The block shown in the side panel. */
  open: BlockNode | undefined;
  edit: (change: (draft: Draft) => Draft) => void;
};

export function Canvas({
  draft,
  graph,
  catalog,
  inert,
  idle,
  onTokenLimits,
  refused,
  open,
  edit,
}: CanvasProps) {
  const { getViewport, setViewport, screenToFlowPosition } = useReactFlow();
  const container = useRef<HTMLDivElement>(null);
  const [start, setStart] = useState<OnConnectStartParams | null>(null);

  const linkable = useMemo(() => {
    if (!start?.nodeId) return null;
    const { nodeId, handleType } = start;
    const ends = graph.blocks.filter(({ id }) => {
      const link = handleType === "source" ? { from: nodeId, to: id } : { from: id, to: nodeId };
      return linkError(graph, link, catalog) === null;
    });
    return new Set([nodeId, ...ends.map(({ id }) => id)]);
  }, [start, graph, catalog]);

  const state = useMemo(
    () => ({ catalog, inert, idle, onTokenLimits, linkable, refused }),
    [catalog, inert, idle, onTokenLimits, linkable, refused],
  );

  // The side panel takes space from the canvas and may cover the block it shows.
  useEffect(() => {
    if (!open || !container.current) return;
    const { x, y, zoom } = getViewport();
    const { clientWidth, clientHeight } = container.current;
    const { width, height } = sizeOf(open);
    const right = shift(open.position.x * zoom + x, width * zoom, clientWidth);
    const down = shift(open.position.y * zoom + y, height * zoom, clientHeight - CONTROLS);
    if (right || down) void setViewport({ x: x + right, y: y + down, zoom });
  }, [open?.id]);

  function drop(event: DragEvent) {
    const data = event.dataTransfer.getData(TARGET_TYPE);
    if (!data) return;
    event.preventDefault();
    const { x, y } = screenToFlowPosition({ x: event.clientX, y: event.clientY });
    // The pointer holds the block by the middle of its header.
    const position = { x: Math.round(x - BLOCK_SIZE.width / 2), y: Math.round(y - 24) };
    const target = JSON.parse(data) as BlockTarget;
    const id = newBlockId();
    edit((d) => addBlock(d, id, target, position, catalog));
  }

  return (
    <div ref={container} className="relative min-h-0 min-w-0 flex-1 bg-inset max-md:h-120 max-md:flex-none">
      <CanvasContext value={state}>
        <ReactFlow
          className="policy-flow"
          aria-label="Policy canvas"
          nodes={draft.nodes}
          edges={draft.edges}
          nodeTypes={nodeTypes}
          onNodesChange={(changes) => edit((d) => ({ ...d, nodes: changes.applyTo(d.nodes) }))}
          onEdgesChange={(changes) => edit((d) => ({ ...d, edges: changes.applyTo(d.edges) }))}
          isValidConnection={(link) => linkError(graph, toEdge(link), catalog) === null}
          onConnect={(link) => edit((d) => addLink(d, toEdge(link)))}
          onConnectStart={(_, from) => setStart(from)}
          onConnectEnd={(_, { isValid, fromNode, fromHandle, toNode }) => {
            setStart(null);
            if (isValid !== false || !fromNode || !toNode) return;
            const [from, to] =
              fromHandle?.type === "source" ? [fromNode.id, toNode.id] : [toNode.id, fromNode.id];
            const reason = linkError(graph, { from, to }, catalog);
            if (reason) toast.error(reason);
          }}
          onDragOver={(event) => {
            if (!event.dataTransfer.types.includes(TARGET_TYPE)) return;
            event.preventDefault();
            event.dataTransfer.dropEffect = "copy";
          }}
          onDrop={drop}
          deleteKeyCode={DELETE_KEYS}
          // React Flow listens on the whole document, also while a list or dialog is open.
          onBeforeDelete={async () => {
            const focused = document.activeElement;
            return focused === document.body || container.current!.contains(focused);
          }}
          // A drag moves a block, a click opens it.
          selectNodesOnDrag={false}
          connectionRadius={32}
          minZoom={0.3}
          maxZoom={1.5}
          fitViewOptions={FIT_VIEW}
        >
          <Background gap={20} size={1.5} />
          <Controls orientation="horizontal" showInteractive={false} fitViewOptions={FIT_VIEW} />
        </ReactFlow>
      </CanvasContext>
      {draft.nodes.length === 0 && (
        <p className="pointer-events-none absolute inset-0 m-auto h-fit max-w-80 px-4 text-center text-muted">
          Add a user or group, a provider and a model, then link them from left to right. Everyone
          on a complete path may use the model at its end.
        </p>
      )}
    </div>
  );
}
