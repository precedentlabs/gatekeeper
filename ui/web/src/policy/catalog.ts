/** Names and facts of what a block can stand for. */
import type { BlockTarget, Group, Model, Provider, User } from "@gatekeeper/shared/api";

export type Catalog = {
  users: ReadonlyMap<number, User>;
  groups: ReadonlyMap<number, Group>;
  providers: ReadonlyMap<number, Provider>;
  models: ReadonlyMap<number, Model>;
};

const byId = <T extends { id: number }>(items: T[]) => new Map(items.map((item) => [item.id, item]));

export const toCatalog = (
  users: User[],
  groups: Group[],
  providers: Provider[],
  models: Model[],
): Catalog => ({
  users: byId(users),
  groups: byId(groups),
  providers: byId(providers),
  models: byId(models),
});

export const publishedModels = (catalog: Catalog, providerId: number): Model[] =>
  [...catalog.models.values()].filter((m) => m.published && m.provider_id === providerId);

/** Whether the user's end date has come. */
export const isAccessOver = ({ ends_at }: User) => ends_at !== null && ends_at <= Date.now();

const counted = (n: number, noun: string) => `${n} ${noun}${n === 1 ? "" : "s"}`;

/** `detail` starts with the kind, such as "Group · 2 members". */
export function describeTarget(
  target: BlockTarget,
  catalog: Catalog,
): { name: string; detail: string } {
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
      const models = publishedModels(catalog, provider.id).length;
      return { name: provider.name, detail: `Provider · ${counted(models, "model")}` };
    }
    case "model": {
      const model = catalog.models.get(target.model_id);
      if (!model) return { name: "Deleted model", detail: "Model" };
      const provider = catalog.providers.get(model.provider_id)?.name;
      return { name: model.public_name, detail: `Model · ${provider}` };
    }
  }
}
