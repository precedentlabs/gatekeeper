import type { Block, BlockTarget, Edge, Model, Provider } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { expect, test } from "vitest";

import { toCatalog } from "./catalog";
import { type Graph, addError, autoLink, grantsNothing, idleBudgets, linkError } from "./graph";

const provider = (id: number): Provider => ({
  id,
  name: `p${id}`,
  per_user_token: false,
  tokens_on_new_host: null,
  tokens_missing: [],
  waiting: 0,
  endpoints: [],
});
const model = (id: number, provider_id: number, published = true): Model => ({
  ...golden.models[0]!, // prices, which no graph rule reads
  id,
  provider_id,
  public_name: `m${id}`,
  display_name: "",
  description: "",
  published,
  endpoints: [],
});

const catalog = toCatalog(
  golden.users,
  golden.groups,
  [provider(10), provider(20)],
  [model(100, 10), model(101, 10, false), model(200, 20)],
  [],
);

const ALICE: BlockTarget = { kind: "user", user_id: 1 };
const BOB: BlockTarget = { kind: "user", user_id: 2 };
/** The same number as Alice, but a group. */
const TEAM: BlockTarget = { kind: "group", group_id: 1 };
const OPENAI: BlockTarget = { kind: "provider", provider_id: 10 };
const VLLM: BlockTarget = { kind: "provider", provider_id: 20 };
const GPT: BlockTarget = { kind: "model", model_id: 100 };
const DRAFT_GPT: BlockTarget = { kind: "model", model_id: 101 };
const LLAMA: BlockTarget = { kind: "model", model_id: 200 };
const UNKNOWN: BlockTarget = { kind: "model", model_id: 999 };
const GONE_USER: BlockTarget = { kind: "user", user_id: 999 };
const GONE_GROUP: BlockTarget = { kind: "group", group_id: 999 };
const GONE_PROVIDER: BlockTarget = { kind: "provider", provider_id: 999 };

const block = (target: BlockTarget, i: number, all_models = false): Block => ({
  id: String(i),
  ...target,
  settings: {
    rpm: null,
    concurrency: null,
    windows: null,
    qos: null,
    budget: null,
    tokens_in: null,
    tokens_out: null,
    all_models,
    counting: "per_member",
  },
  x: 0,
  y: 0,
});

type Links = [number, number][];
const edge = ([from, to]: [number, number]): Edge => ({ from: String(from), to: String(to) });

/** A block's position in `targets` is its id. */
const graph = (targets: BlockTarget[], links: Links = []): Graph => ({
  blocks: targets.map((target, i) => block(target, i)),
  edges: links.map(edge),
});

test.each<[string, BlockTarget[], Links, [number, number], RegExp | null]>([
  ["user to provider", [ALICE, OPENAI], [], [0, 1], null],
  ["group to provider", [TEAM, OPENAI], [], [0, 1], null],
  ["second subject of a provider", [ALICE, TEAM, OPENAI], [[0, 2]], [1, 2], null],
  ["second provider of a subject", [ALICE, OPENAI, VLLM], [[0, 1]], [0, 2], null],
  ["provider to its model", [OPENAI, GPT], [], [0, 1], null],
  ["same model under another block", [OPENAI, OPENAI, GPT, GPT], [[0, 2]], [1, 3], null],
  ["subject to model", [ALICE, GPT], [], [0, 1], /^A link goes/],
  ["subject to subject", [ALICE, TEAM], [], [0, 1], /^A link goes/],
  ["provider to subject", [ALICE, OPENAI], [], [1, 0], /^A link goes/],
  ["model to provider", [OPENAI, GPT], [], [1, 0], /^A link goes/],
  ["block to itself", [OPENAI], [], [0, 0], /^A link goes/],
  ["missing block", [ALICE], [], [0, 7], /^A link goes/],
  ["the same link again", [ALICE, OPENAI], [[0, 1]], [0, 1], /only one block of the same provider/],
  [
    "two blocks of one provider",
    [ALICE, OPENAI, OPENAI],
    [[0, 1]],
    [0, 2],
    /only one block of the same provider/,
  ],
  ["second parent", [OPENAI, OPENAI, GPT], [[0, 2]], [1, 2], /only one provider block/],
  ["other provider's model", [OPENAI, LLAMA], [], [0, 1], /only to its own provider/],
  ["unknown model", [OPENAI, UNKNOWN], [], [0, 1], /only to its own provider/],
  ["model twice under a block", [OPENAI, GPT, GPT], [[0, 1]], [0, 2], /only once under a provider/],
])("link rule: %s", (_, targets, links, link, error) => {
  const result = linkError(graph(targets, links), edge(link), catalog);
  if (error) expect(result).toMatch(error);
  else expect(result).toBeNull();
});

test.each<[string, BlockTarget[], Links, BlockTarget, boolean]>([
  ["first user", [TEAM], [], ALICE, true],
  ["user again", [ALICE], [], ALICE, false],
  ["group again", [TEAM], [], TEAM, false],
  ["provider again", [OPENAI], [], OPENAI, true],
  ["model without a provider block", [GPT], [], GPT, true],
  ["model that is there but not linked", [OPENAI, GPT], [], GPT, true],
  ["model linked to the only block", [OPENAI, GPT], [[0, 1]], GPT, false],
  ["model linked to one of two blocks", [OPENAI, OPENAI, GPT], [[0, 2]], GPT, true],
])("palette: %s can be added: %#", (_, targets, links, target, free) => {
  expect(addError(graph(targets, links), target, catalog) === null).toBe(free);
});

test.each<[string, BlockTarget[], BlockTarget, string | null]>([
  ["one block of its provider", [VLLM, OPENAI], GPT, "1"],
  ["no block of its provider", [VLLM], GPT, null],
  ["two blocks of its provider", [OPENAI, OPENAI], GPT, null],
  ["not a model", [ALICE], OPENAI, null],
])("dropped block with %s", (_, targets, target, parent) => {
  const link = autoLink(graph(targets), block(target, 9), catalog);
  expect(link).toEqual(parent && { from: parent, to: "9" });
});

test("a dropped model is not linked twice to its only provider block", () => {
  expect(autoLink(graph([OPENAI, GPT], [[0, 1]]), block(GPT, 9), catalog)).toBeNull();
});

test.each<[string, Graph, string[]]>([
  ["complete path", graph([ALICE, OPENAI, GPT], [[0, 1], [1, 2]]), []],
  ["nothing linked", graph([ALICE, OPENAI, GPT]), ["0", "1", "2"]],
  ["provider without a model", graph([ALICE, OPENAI], [[0, 1]]), ["0", "1"]],
  ["model without a subject", graph([OPENAI, GPT], [[0, 1]]), ["0", "1"]],
  ["unpublished model", graph([ALICE, OPENAI, DRAFT_GPT], [[0, 1], [1, 2]]), ["0", "1", "2"]],
  ["deleted user", graph([GONE_USER, OPENAI, GPT], [[0, 1], [1, 2]]), ["0", "1", "2"]],
  [
    "deleted group beside a user",
    graph([GONE_GROUP, BOB, OPENAI, GPT], [[0, 2], [1, 2], [2, 3]]),
    ["0"],
  ],
  [
    "deleted provider with all models",
    { blocks: [block(ALICE, 0), block(GONE_PROVIDER, 1, true)], edges: [edge([0, 1])] },
    ["0", "1"],
  ],
  ["deleted model", graph([ALICE, OPENAI, UNKNOWN], [[0, 1], [1, 2]]), ["0", "1", "2"]],
  [
    "one of two providers is complete",
    graph([ALICE, OPENAI, GPT, VLLM, BOB], [[0, 1], [1, 2], [0, 3], [4, 3]]),
    ["3", "4"],
  ],
  [
    "all models without a model block",
    { ...graph([ALICE], [[0, 1]]), blocks: [block(ALICE, 0), block(OPENAI, 1, true)] },
    [],
  ],
  [
    "all models without a subject",
    { blocks: [block(OPENAI, 0, true), block(GPT, 1)], edges: [edge([0, 1])] },
    ["0", "1"],
  ],
])("grants nothing: %s", (_, policy, inert) => {
  expect([...grantsNothing(policy, catalog).keys()]).toEqual(inert);
});

/** Provider 30 is assigned, with a model of every state; provider 40 was withdrawn. */
const offered = (id: number, assigned = true, hidden_by_own = false) => ({
  ...golden.assigned_providers[0]!.models[0]!,
  id,
  assigned,
  hidden_by_own,
});
const global = toCatalog(golden.users, golden.groups, [], [], [
  {
    ...golden.assigned_providers[0]!,
    id: 30,
    models: [offered(300), offered(301, false), offered(302, true, true)],
  },
  { ...golden.assigned_providers[0]!, id: 40, assigned: false, models: [offered(400, false)] },
]);
const KEPT: BlockTarget = { kind: "provider", provider_id: 30 };
const WITHDRAWN: BlockTarget = { kind: "provider", provider_id: 40 };
const NOT_ASSIGNED = "No longer assigned to your organization.";
const HIDDEN = "Hidden by your own model of the same name.";
const NO_MODEL = "No model is linked to its providers.";
const LINK_A_MODEL = "Link a published model to it or turn on “All models”.";

test.each<[string, BlockTarget, number, boolean, (string | null)[]]>([
  ["an assigned model", KEPT, 300, false, [null, null, null]],
  ["a withdrawn model", KEPT, 301, false, [NO_MODEL, LINK_A_MODEL, NOT_ASSIGNED]],
  ["a hidden model", KEPT, 302, false, [NO_MODEL, LINK_A_MODEL, HIDDEN]],
  ["a withdrawn model below all models", KEPT, 301, true, [null, null, NOT_ASSIGNED]],
  ["a hidden model below all models", KEPT, 302, true, [null, null, HIDDEN]],
  [
    "a withdrawn provider with all models",
    WITHDRAWN,
    400,
    true,
    [NO_MODEL, NOT_ASSIGNED, NOT_ASSIGNED],
  ],
])("grants nothing of the service: %s", (_, provider, model, all_models, reasons) => {
  const target: BlockTarget = { kind: "model", model_id: model };
  const policy = {
    blocks: [block(ALICE, 0), block(provider, 1, all_models), block(target, 2)],
    edges: [edge([0, 1]), edge([1, 2])],
  };
  const found = grantsNothing(policy, global);
  expect(["0", "1", "2"].map((id) => found.get(id) ?? null)).toEqual(reasons);
});

const NO_PRICES = {
  price_in: null,
  price_cache_read: null,
  price_cache_write: null,
  price_out: null,
};
const ZERO_PRICES = { price_in: 0, price_cache_read: null, price_cache_write: null, price_out: 0 };

/** Provider 10 has a model of every kind of price; provider 20 one without prices. */
const priced = toCatalog(
  golden.users,
  golden.groups,
  [provider(10), provider(20)],
  [
    { ...model(100, 10), ...NO_PRICES, unpriced: true },
    { ...model(101, 10), ...ZERO_PRICES, unpriced: false },
    { ...model(102, 10), unpriced: false },
    { ...model(103, 10), ...ZERO_PRICES, price_out: 5, unpriced: false },
    { ...model(104, 10), ...NO_PRICES, price_in: 5, unpriced: true },
    { ...model(106, 10), ...NO_PRICES, price_cache_read: 5, unpriced: true },
    { ...model(107, 10), ...NO_PRICES, price_cache_write: 5, unpriced: true },
    { ...model(105, 10, false), ...NO_PRICES, unpriced: true },
    { ...model(200, 20), ...NO_PRICES, unpriced: true },
  ],
  [],
);
const gpt = (id: number): BlockTarget => ({ kind: "model", model_id: id });

type Monthly = Partial<Pick<Block["settings"], "budget" | "tokens_in" | "tokens_out">>;

const limited = (policy: Graph, limits: Monthly[]): Graph => ({
  ...policy,
  blocks: policy.blocks.map((b, i) => ({ ...b, settings: { ...b.settings, ...limits[i] } })),
});

const SPEND: Monthly = { budget: 1 };

/** Alice (0), a provider block (1) and a model block (2), each with its monthly limits. */
test.each<[string, Monthly, Monthly, Monthly, string | null]>([
  ["no budget", {}, {}, {}, null],
  ["budget on the user", SPEND, {}, {}, "0"],
  ["budget on the provider", {}, SPEND, {}, "1"],
  ["budget on the model", {}, {}, SPEND, "2"],
  ["the nearest of two budgets", SPEND, SPEND, {}, "1"],
  ["unlimited budget nearer", SPEND, { budget: "unlimited" }, {}, null],
  ["input limit nearer the model", {}, SPEND, { tokens_in: 5 }, null],
  ["output limit farther from the model", { tokens_out: 5 }, {}, SPEND, null],
  ["token limit beside the budget", {}, { budget: 1, tokens_out: 5 }, {}, null],
  ["unlimited tokens nearer than a limit", { tokens_in: 5 }, SPEND, { tokens_in: "unlimited" }, "1"],
  [
    "unlimited input tokens, limited output tokens",
    { tokens_out: 5 },
    SPEND,
    { tokens_in: "unlimited" },
    null,
  ],
])("idle budget: %s", (_, subject, parent, own, at) => {
  const policy = limited(graph([ALICE, OPENAI, gpt(100)], [[0, 1], [1, 2]]), [subject, parent, own]);
  expect(idleBudgets(policy, priced)).toEqual(new Map(at ? [[at, new Set(["m100"])]] : []));
});

test.each<[string, number, boolean]>([
  ["no prices", 100, true],
  ["priced 0", 101, true],
  ["priced", 102, false],
  ["free input, priced output", 103, false],
  // Unpriced, but its input costs money and so counts toward the budget.
  ["an input price only", 104, false],
  ["a cache read price only", 106, false],
  ["a cache write price only", 107, false],
  ["unpublished, so nothing uses it", 105, false],
])("idle budget for a model with %s", (_, id, idle) => {
  const policy = limited(graph([ALICE, OPENAI, gpt(id)], [[0, 1], [1, 2]]), [SPEND]);
  expect(idleBudgets(policy, priced).has("0")).toBe(idle);
});

test.each<[string, Graph, [string, string[]][]]>([
  [
    "a model is not used without a link or all models",
    limited(graph([ALICE, OPENAI, gpt(100)], [[0, 1]]), [SPEND]),
    [],
  ],
  [
    "all models, without the one whose block limits tokens",
    limited(
      {
        blocks: [block(ALICE, 0), block(OPENAI, 1, true), block(gpt(101), 2)],
        edges: [edge([0, 1]), edge([1, 2])],
      },
      [{}, SPEND, { tokens_in: 5 }],
    ),
    [["1", ["m100"]]],
  ],
  ["no subject", limited(graph([OPENAI, gpt(100)], [[0, 1]]), [SPEND]), []],
  [
    "deleted user",
    limited(graph([GONE_USER, OPENAI, gpt(100)], [[0, 1], [1, 2]]), [{}, SPEND]),
    [],
  ],
  [
    "one budget over the models of two providers",
    limited(
      graph(
        [ALICE, OPENAI, gpt(100), VLLM, gpt(200), BOB],
        [[0, 1], [1, 2], [0, 3], [3, 4], [5, 3]],
      ),
      [SPEND],
    ),
    [["0", ["m100", "m200"]]],
  ],
])("idle budgets: %s", (_, policy, idle) => {
  expect(idleBudgets(policy, priced)).toEqual(
    new Map(idle.map(([id, names]) => [id, new Set(names)])),
  );
});
