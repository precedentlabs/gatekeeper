/** Names and facts of what a block can stand for. */
import type {
  AssignedProvider,
  BlockTarget,
  Group,
  Model,
  PriceFields,
  Provider,
  User,
} from "@gatekeeper/shared/api";

import { isOver } from "../end-date/EndDateField";

const NOT_PUBLISHED = "The model is not published.";
const NOT_ASSIGNED = "No longer assigned to your organization.";
const HIDDEN = "Hidden by your own model of the same name.";

/**
 * `global` is what the service provides. `withheld` is why a provider or model cannot be used now,
 * though its blocks stay.
 */
type Offer = { global?: true; withheld?: string | undefined };
type CatalogProvider = Pick<Provider, "id" | "name"> & Offer;
export type CatalogModel = PriceFields &
  Pick<Model, "id" | "provider_id" | "public_name" | "display_name"> &
  Offer;

export type Catalog = {
  users: ReadonlyMap<number, User>;
  groups: ReadonlyMap<number, Group>;
  providers: ReadonlyMap<number, CatalogProvider>;
  models: ReadonlyMap<number, CatalogModel>;
};

const byId = <T extends { id: number }>(items: T[]) => new Map(items.map((item) => [item.id, item]));

/** `providers` and `models` are the organization's own, `global` what the service assigns or assigned. */
export const toCatalog = (
  users: User[],
  groups: Group[],
  providers: Provider[],
  models: Model[],
  global: AssignedProvider[],
): Catalog => ({
  users: byId(users),
  groups: byId(groups),
  providers: byId<CatalogProvider>([
    ...providers,
    ...global.map(({ id, name, assigned }) => ({
      id,
      name,
      global: true as const,
      withheld: assigned ? undefined : NOT_ASSIGNED,
    })),
  ]),
  models: byId<CatalogModel>([
    ...models.map((model) => ({
      ...model,
      withheld: model.published ? undefined : NOT_PUBLISHED,
    })),
    ...global.flatMap((provider) =>
      provider.models.map((model) => ({
        ...model,
        provider_id: provider.id,
        global: true as const,
        withheld: !model.assigned ? NOT_ASSIGNED : model.hidden_by_own ? HIDDEN : undefined,
      })),
    ),
  ]),
});

/** The models of a provider that a path can let a request through to. */
export const grantableModels = (catalog: Catalog, providerId: number): CatalogModel[] =>
  [...catalog.models.values()].filter((m) => m.provider_id === providerId && !m.withheld);

/** Whether the user's end date has come. */
export const isAccessOver = ({ ends_at }: User) => isOver(ends_at);

const counted = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;

/** `detail` starts with the kind, such as "Group · 2 members"; `global` as in the catalog. */
export function describeTarget(
  target: BlockTarget,
  catalog: Catalog,
): { name: string; detail: string; global?: true | undefined } {
  switch (target.kind) {
    case "user": {
      const user = catalog.users.get(target.user_id);
      if (!user) return { name: "Deleted user", detail: "User" };
      const state = user.enabled && !isAccessOver(user) ? "" : " · disabled";
      return { name: user.display_name || user.username, detail: `User · ${user.username}${state}` };
    }
    case "group": {
      const group = catalog.groups.get(target.group_id);
      if (!group) return { name: "Deleted group", detail: "Group" };
      return { name: group.name, detail: `Group · ${counted(group.user_ids.length, "member")}` };
    }
    case "provider": {
      const provider = catalog.providers.get(target.provider_id);
      if (!provider) return { name: "Deleted provider", detail: "Provider" };
      const models = grantableModels(catalog, provider.id).length;
      const detail = `Provider · ${counted(models, "model")}`;
      return { name: provider.name, detail, global: provider.global };
    }
    case "model": {
      const model = catalog.models.get(target.model_id);
      if (!model) return { name: "Deleted model", detail: "Model" };
      const provider = catalog.providers.get(model.provider_id)?.name;
      return { name: model.public_name, detail: `Model · ${provider}`, global: model.global };
    }
  }
}
