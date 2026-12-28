import { golden } from "@gatekeeper/shared/fixtures";
import { expect, test } from "vitest";

import { type ModelDraft, type ModelWrites, publishModel } from "./publish";

const draft: ModelDraft = {
  id: null,
  provider_id: 3,
  public_name: "coder",
  display_name: "Coder",
  description: "",
  published: false,
  endpoints: [
    {
      endpoint_id: 3,
      upstream_name: "Qwen/Qwen3-Coder",
      price_in: 0,
      price_cache_read: null,
      price_cache_write: null,
      price_out: 0,
    },
  ],
};

/** Records what is sent, in order; `refused` names the write that fails. */
function server(refused?: keyof ModelWrites) {
  const sent: unknown[] = [];
  const answer = async (name: keyof ModelWrites, body: unknown) => {
    sent.push([name, body]);
    if (name === refused) throw new Error("refused");
    return golden.models[0]!;
  };
  const writes: ModelWrites = {
    create: (model) => answer("create", model),
    update: (model) => answer("update", model),
    prices: (rows) => answer("prices", rows),
  };
  return { writes, sent };
}

const model = {
  public_name: "coder",
  display_name: "Coder",
  description: "",
  endpoints: [{ endpoint_id: 3, upstream_name: "Qwen/Qwen3-Coder" }],
};
const row = {
  model_id: 1,
  endpoint_id: 3,
  price_in: 0,
  price_cache_read: null,
  price_cache_write: null,
  price_out: 0,
};
const create = ["create", { ...model, provider_id: 3, published: false }];
const unpublished = ["update", { ...model, id: 1, published: false }];
const published = ["update", { ...model, id: 1, published: true }];
const prices = ["prices", [row]];

test.each<[string, Partial<ModelDraft>, keyof ModelWrites | undefined, unknown[]]>([
  ["new: created unpublished, priced, then published", {}, undefined, [create, prices, published]],
  ["new: refused prices leave it unpublished", {}, "prices", [create, prices]],
  ["new: refused model gets no prices", {}, "create", [create]],
  ["retry: the model is updated, not created again", { id: 1 }, undefined, [unpublished, prices, published]],
  ["published: stays published throughout", { id: 1, published: true }, undefined, [published, prices]],
])("%s", async (name, change, refused, expected) => {
  const { writes, sent } = server(refused);
  const created: number[] = [];
  const run = publishModel(writes, { ...draft, ...change }, (id) => created.push(id));
  if (refused) await expect(run).rejects.toThrow("refused");
  else await run;
  expect(sent, name).toStrictEqual(expected);
  expect(created, name).toEqual(change.id === undefined && refused !== "create" ? [1] : []);
});
