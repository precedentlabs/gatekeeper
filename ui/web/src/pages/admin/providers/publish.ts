import type {
  Model,
  ModelCreate,
  ModelUpdate,
  PriceFields,
  PriceUpdate,
} from "@gatekeeper/shared/api";

export type ModelDraft = {
  /** `null` until the model exists. */
  id: number | null;
  provider_id: number;
  public_name: string;
  display_name: string;
  description: string;
  /** Whether the server has it published now. */
  published: boolean;
  endpoints: (PriceFields & { endpoint_id: number; upstream_name: string })[];
};

/** What a model write says about its endpoints; prices and flags are not part of it. */
export const servedBy = (endpoints: ModelUpdate["endpoints"]): ModelUpdate["endpoints"] =>
  endpoints.map(({ endpoint_id, upstream_name }) => ({ endpoint_id, upstream_name }));

export type ModelWrites = {
  create: (model: ModelCreate) => Promise<Model>;
  update: (model: ModelUpdate & { id: number }) => Promise<unknown>;
  prices: (rows: PriceUpdate[]) => Promise<unknown>;
};

/**
 * Stores a model with its prices and leaves it published. A new model is created unpublished and
 * published last, so that a failure on the way never offers an unpriced model. `onCreated` hands
 * out the id, which a retry must pass back in the draft.
 */
export async function publishModel(
  writes: ModelWrites,
  { id, provider_id, endpoints, ...fields }: ModelDraft,
  onCreated: (id: number) => void,
): Promise<void> {
  const model = { ...fields, endpoints: servedBy(endpoints) };
  let model_id: number;
  if (id === null) {
    model_id = (await writes.create({ ...model, provider_id, published: false })).id;
    onCreated(model_id);
  } else {
    model_id = id;
    await writes.update({ ...model, id });
  }
  await writes.prices(endpoints.map(({ upstream_name: _, ...row }) => ({ ...row, model_id })));
  if (!fields.published) await writes.update({ ...model, id: model_id, published: true });
}
