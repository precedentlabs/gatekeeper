// @vitest-environment jsdom
import type { BlockTarget, Policy } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { renderHook } from "@testing-library/react";
import { expect, test } from "vitest";

import { toCatalog } from "./catalog";
import {
  type Draft,
  addBlock,
  addLink,
  changeSettings,
  freePosition,
  graphOf,
  newBlockId,
  openDraft,
  removeBlock,
  removeLink,
  select,
  sizeOf,
  toPolicy,
  useGraph,
} from "./store";
import { tidy } from "./tidy";

const catalog = toCatalog(golden.users, golden.groups, golden.providers, golden.models, []);
const [engineering, night] = golden.policies as [Policy, Policy];
const [GROUP, ANTHROPIC, CLAUDE, LOCAL, CAROL] = engineering.blocks.map(({ id }) => id) as [
  string,
  string,
  string,
  string,
  string,
];
const QWEN: BlockTarget = { kind: "model", model_id: 3 };

test.each([engineering, night])("$name survives the canvas unchanged", (policy) => {
  expect(toPolicy(openDraft(policy), policy)).toEqual(policy);
});

test("a moved block is saved where it is now, all others as they were", () => {
  const draft = openDraft(engineering);
  draft.nodes[0] = { ...draft.nodes[0]!, position: { x: -12.25, y: 7 } };
  const [moved, ...others] = toPolicy(draft, engineering).blocks;
  expect(moved).toEqual({ ...engineering.blocks[0], x: -12.25, y: 7 });
  expect(others).toEqual(engineering.blocks.slice(1));
});

test("a dropped model inherits everything and is linked to its provider", () => {
  const draft = addBlock(openDraft(engineering), "new", QWEN, { x: 5, y: 6 }, catalog);
  const { blocks, edges } = toPolicy(draft, engineering);
  expect(blocks.at(-1)).toEqual({
    id: "new",
    ...QWEN,
    settings: {
      rpm: null,
      concurrency: null,
      windows: null,
      qos: null,
      budget: null,
      tokens_in: null,
      tokens_out: null,
      all_models: false,
      counting: "per_member",
    },
    x: 5,
    y: 6,
  });
  expect(edges).toEqual([...engineering.edges, { from: LOCAL, to: "new" }]);
});

test("removing a block removes its links and nothing else", () => {
  const { blocks, edges } = toPolicy(removeBlock(openDraft(engineering), ANTHROPIC), engineering);
  expect(blocks.map(({ id }) => id)).toEqual([GROUP, CLAUDE, LOCAL, CAROL]);
  expect(edges).toEqual([{ from: GROUP, to: LOCAL }]);
});

test("a changed setting leaves the other settings and blocks alone", () => {
  const draft = changeSettings(openDraft(engineering), GROUP, { rpm: "unlimited" });
  const [group, ...others] = toPolicy(draft, engineering).blocks;
  expect(group?.settings).toEqual({ ...engineering.blocks[0]!.settings, rpm: "unlimited" });
  expect(others).toEqual(engineering.blocks.slice(1));
});

test("new block ids are distinct random UUIDs", () => {
  const ids = Array.from({ length: 50 }, newBlockId);
  for (const id of ids) {
    expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  }
  expect(new Set(ids).size).toBe(50);
});

test.each<[string, (draft: Draft) => Draft, boolean]>([
  ["moving all blocks", tidy, true],
  ["selecting a block", (d) => select(d, GROUP), true],
  ["renaming the policy", (d) => ({ ...d, name: "Mine" }), true],
  ["changing a setting", (d) => changeSettings(d, GROUP, { rpm: 1 }), false],
  ["adding a block", (d) => addBlock(d, "new", QWEN, { x: 0, y: 0 }, catalog), false],
  ["removing a block without links", (d) => removeBlock(d, CAROL), false],
  ["adding a link", (d) => addLink(d, { from: CAROL, to: LOCAL }), false],
  [
    "replacing a link",
    (d) => addLink(removeLink(d, engineering.edges[0]!), { from: CAROL, to: LOCAL }),
    false,
  ],
])("the graph for the rules after %s", (_, change, isSame) => {
  const before = openDraft(engineering);
  const { result, rerender } = renderHook(useGraph, { initialProps: before });
  const graph = result.current;
  const after = change(before);
  rerender(after);
  if (isSame) expect(result.current).toBe(graph);
  else expect(result.current).toEqual(graphOf(after));
});

test("tidy puts every kind in its own column without overlap, linked or not", () => {
  let draft = openDraft(engineering);
  for (const [id, target] of [
    ["loose provider", { kind: "provider", provider_id: 1 }],
    ["loose model", QWEN],
    ["another loose model", QWEN],
  ] satisfies [string, BlockTarget][]) {
    draft = addBlock(draft, id, target, { x: 0, y: 0 }, catalog);
  }
  // Only the first of the two models was linked to "local"; cut that link too.
  draft = { ...draft, edges: draft.edges.filter((edge) => edge.target !== "loose model") };
  const { nodes } = tidy(draft);
  const columns = Object.groupBy(nodes, (node) => node.position.x);
  const kinds = Object.keys(columns)
    .sort((a, b) => Number(a) - Number(b))
    .map((x) => [...new Set(columns[Number(x)]!.map((node) => node.type))]);
  expect(kinds).toEqual([["subject"], ["provider"], ["model"]]);
  for (const column of Object.values(columns)) {
    const sorted = column!.toSorted((a, b) => a.position.y - b.position.y);
    for (const [i, node] of sorted.slice(1).entries()) {
      const above = sorted[i]!;
      expect(node.position.y).toBeGreaterThan(above.position.y + sizeOf(above).height);
    }
  }
});

test.each<[string, BlockTarget, number[], { x: number; y: number }]>([
  ["below its column", { kind: "user", user_id: 1 }, [0, 1, 2, 3, 4], { x: 0.5, y: 546.5 }],
  ["right of the subjects", QWEN, [0], { x: 640.5, y: 80.5 }],
  ["left of the models", { kind: "user", user_id: 1 }, [2], { x: 0.5, y: 0.5 }],
  ["on an empty canvas", QWEN, [], { x: 0, y: 0 }],
])("a clicked item goes %s", (_, target, blocks, expected) => {
  const draft = openDraft({ ...engineering, blocks: blocks.map((i) => engineering.blocks[i]!) });
  expect(freePosition(draft, target)).toEqual(expected);
});
