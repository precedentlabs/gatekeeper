/** The graph rules of docs/design.md step 5; the server checks the same ones in `gk_policy::validate`. */
import type { Block, BlockTarget, Edge, Policy } from "@gatekeeper/shared/api";

import { type Catalog, type CatalogModel, grantableModels } from "./catalog";

export type Graph = Pick<Policy, "blocks" | "edges">;

export const isSubject = (
  target: BlockTarget,
): target is Extract<BlockTarget, { kind: "user" | "group" }> =>
  target.kind === "user" || target.kind === "group";

const isProvider = (block: Block | undefined, providerId: number) =>
  block?.kind === "provider" && block.provider_id === providerId;

const isModel = (block: Block | undefined, modelId: number) =>
  block?.kind === "model" && block.model_id === modelId;

const isSameSubject = (a: BlockTarget, b: BlockTarget) =>
  (a.kind === "user" && b.kind === "user" && a.user_id === b.user_id) ||
  (a.kind === "group" && b.kind === "group" && a.group_id === b.group_id);

const byId = (graph: Graph) => new Map(graph.blocks.map((block) => [block.id, block]));

/** Why the link cannot be added to a graph that follows the rules, or `null` if it can. */
export function linkError(graph: Graph, link: Edge, catalog: Catalog): string | null {
  const blocks = byId(graph);
  const from = blocks.get(link.from);
  const to = blocks.get(link.to);
  if (from && isSubject(from) && to?.kind === "provider") {
    return graph.edges.some(
      (edge) => edge.from === from.id && isProvider(blocks.get(edge.to), to.provider_id),
    )
      ? "A user or group can be linked to only one block of the same provider."
      : null;
  }
  if (from?.kind === "provider" && to?.kind === "model") {
    if (graph.edges.some((edge) => edge.to === to.id)) {
      return "A model block can be linked to only one provider block.";
    }
    if (catalog.models.get(to.model_id)?.provider_id !== from.provider_id) {
      return "A model can be linked only to its own provider.";
    }
    return graph.edges.some(
      (edge) => edge.from === from.id && isModel(blocks.get(edge.to), to.model_id),
    )
      ? "A model can appear only once under a provider block."
      : null;
  }
  return "A link goes from a user or group to a provider, or from a provider to a model.";
}

const providerBlocks = (graph: Graph, modelId: number, catalog: Catalog) => {
  const providerId = catalog.models.get(modelId)?.provider_id;
  return graph.blocks.filter((b) => b.kind === "provider" && b.provider_id === providerId);
};

/** Why another block for `target` has no use, or `null` if it can be added. */
export function addError(graph: Graph, target: BlockTarget, catalog: Catalog): string | null {
  if (isSubject(target)) {
    return graph.blocks.some((block) => isSameSubject(block, target))
      ? "Already on the canvas"
      : null;
  }
  if (target.kind !== "model") return null;
  const blocks = byId(graph);
  const parents = providerBlocks(graph, target.model_id, catalog);
  const linked = parents.filter((parent) =>
    graph.edges.some((e) => e.from === parent.id && isModel(blocks.get(e.to), target.model_id)),
  );
  return parents.length > 0 && linked.length === parents.length
    ? "Already linked to its provider"
    : null;
}

/** The link a new model block gets: only when one block of its provider is on the canvas. */
export function autoLink(graph: Graph, block: Block, catalog: Catalog): Edge | null {
  if (block.kind !== "model") return null;
  const [parent, ...others] = providerBlocks(graph, block.model_id, catalog);
  if (!parent || others.length > 0) return null;
  const link = { from: parent.id, to: block.id };
  const next = { blocks: [...graph.blocks, block], edges: graph.edges };
  return linkError(next, link, catalog) === null ? link : null;
}

function exists(target: BlockTarget, { users, groups, providers, models }: Catalog): boolean {
  switch (target.kind) {
    case "user":
      return users.has(target.user_id);
    case "group":
      return groups.has(target.group_id);
    case "provider":
      return providers.has(target.provider_id);
    case "model":
      return models.has(target.model_id);
  }
}

/** Why the block's provider or model cannot be used now, if it cannot. */
function withheld(target: BlockTarget, { providers, models }: Catalog): string | undefined {
  if (target.kind === "provider") return providers.get(target.provider_id)?.withheld;
  if (target.kind === "model") return models.get(target.model_id)?.withheld;
  return undefined;
}

/** Blocks on no complete path from a user or group to a usable model, with what is missing. */
export function grantsNothing(graph: Graph, catalog: Catalog): Map<string, string> {
  // Nothing leads through a block whose user, group, provider or model was deleted.
  const blocks = byId({ ...graph, blocks: graph.blocks.filter((b) => exists(b, catalog)) });
  const edges = graph.edges.filter((edge) => blocks.has(edge.from) && blocks.has(edge.to));
  const sources = (id: string) => edges.filter((edge) => edge.to === id);
  const targets = (id: string) =>
    edges.filter((edge) => edge.from === id).map((edge) => blocks.get(edge.to));
  const grantable = (block: Block | undefined) =>
    block?.kind === "model" && !withheld(block, catalog);
  const opens = (block: Block | undefined) =>
    block?.kind === "provider" &&
    !withheld(block, catalog) &&
    (block.settings.all_models || targets(block.id).some(grantable));

  const missing = (block: Block): string | null => {
    if (!blocks.has(block.id)) return `The ${block.kind} was deleted.`;
    const reason = withheld(block, catalog);
    if (reason) return reason;
    if (isSubject(block)) {
      const providers = targets(block.id);
      if (providers.length === 0) return "Link it to a provider.";
      return providers.some(opens) ? null : "No model is linked to its providers.";
    }
    if (block.kind === "provider") {
      if (sources(block.id).length === 0) return "Link a user or group to it.";
      return opens(block) ? null : "Link a published model to it or turn on “All models”.";
    }
    const [parent] = sources(block.id);
    if (!parent) return "Link its provider to it.";
    return sources(parent.from).length > 0 ? null : "No user or group is linked to its provider.";
  };

  return new Map(
    graph.blocks.flatMap((block) => {
      const reason = missing(block);
      return reason === null ? [] : [[block.id, reason] as const];
    }),
  );
}

/** A budget counts costs, and a model with no price above 0 has none. */
export const spendsNothing = (model: CatalogModel) =>
  !(model.price_in || model.price_cache_read || model.price_cache_write || model.price_out);

/**
 * The blocks whose budget does not limit a model at the end of one of their paths, since it spends
 * nothing and no block of that path limits its tokens, with the names of those models.
 */
export function idleBudgets(graph: Graph, catalog: Catalog): Map<string, Set<string>> {
  const blocks = byId(graph);
  const targets = (id: string) =>
    graph.edges.flatMap((edge) => (edge.from === id ? (blocks.get(edge.to) ?? []) : []));
  const found = new Map<string, Set<string>>();

  for (const subject of graph.blocks) {
    if (!isSubject(subject) || !exists(subject, catalog)) continue;
    for (const provider of targets(subject.id)) {
      if (provider.kind !== "provider") continue;
      const linked = targets(provider.id);
      for (const model of grantableModels(catalog, provider.provider_id)) {
        const own = linked.find((block) => isModel(block, model.id));
        if (!spendsNothing(model) || (!own && !provider.settings.all_models)) continue;
        const path = own ? [own, provider, subject] : [provider, subject];
        /** The block whose value counts, the one nearest the model, unless that is "unlimited". */
        const limiting = (limit: "budget" | "tokens_in" | "tokens_out") => {
          const setter = path.find((block) => block.settings[limit] !== null);
          return typeof setter?.settings[limit] === "number" ? setter : undefined;
        };
        const budgeted = limiting("budget");
        if (!budgeted || limiting("tokens_in") || limiting("tokens_out")) continue;
        found.set(budgeted.id, (found.get(budgeted.id) ?? new Set()).add(model.public_name));
      }
    }
  }
  return found;
}
