import type {
  Model,
  ModelCreate,
  ModelUpdate,
  PriceFields,
  PriceUpdate,
} from "@gatekeeper/shared/api";

export type ModelDraft = ModelUpdate & {
  /** `null` until the model exists. */
  id: number | null;
  provider_id: number;
  /** `null` when none were typed: the stored ones stay. */
  prices: PriceFields | null;
};

export type ModelWrites = {
  create: (model: ModelCreate) => Promise<Model>;
  update: (model: ModelUpdate & { id: number }) => Promise<unknown>;
  prices: (rows: PriceUpdate[]) => Promise<unknown>;
};

/**
 * Stores a model with its prices and leaves it published. A new model is created unpublished and
 * published last, so that a failure on the way never offers it without the typed prices.
 * `published` of the draft says whether the server has it published now. `onCreated` hands out the
 * id, which a retry must pass back in the draft.
 */
export async function publishModel(
  writes: ModelWrites,
  { id, provider_id, prices, ...model }: ModelDraft,
  onCreated: (id: number) => void,
): Promise<void> {
  let model_id: number;
  if (id === null) {
    model_id = (await writes.create({ ...model, provider_id, published: false })).id;
    onCreated(model_id);
  } else {
    model_id = id;
    await writes.update({ ...model, id });
  }
  if (prices) await writes.prices([{ model_id, ...prices }]);
  if (!model.published) await writes.update({ ...model, id: model_id, published: true });
}
