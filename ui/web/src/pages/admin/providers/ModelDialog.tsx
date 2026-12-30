import type { Model, Provider } from "@gatekeeper/shared/api";
import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { useState } from "react";

import type { ApiError } from "../../../api/client";
import { useCreateModel, useUpdateModel } from "../../../api/models";
import { useSavePrices } from "../../../api/prices";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { EMBEDDINGS_HINT, PriceInput } from "./PriceInput";
import { EMPTY_DRAFT, PRICE_FIELDS, type PriceDraft, draftOf, parsePrices } from "./prices";
import { publishModel } from "./publish";

/** A discovered model to publish, or a model that exists. */
export type ModelTarget = { upstream: string } | { model: Model };

type ModelDialogProps = {
  provider: Provider;
  target: ModelTarget;
  /** Every model the organization has, own and assigned: the default name avoids theirs. */
  models: Pick<Model, "public_name">[];
  onClose: () => void;
};

/** The upstream name, or `<provider>/<name>` when another model has it. */
const defaultPublicName = (
  upstream: string,
  provider: string,
  models: ModelDialogProps["models"],
) => (models.some((model) => model.public_name === upstream) ? `${provider}/${upstream}` : upstream);

function initialDraft({ provider, target, models }: Omit<ModelDialogProps, "onClose">) {
  const model = "model" in target ? target.model : null;
  const upstream =
    "upstream" in target ? target.upstream : (target.model.endpoints[0]?.upstream_name ?? "");
  return {
    id: model?.id ?? null,
    published: model?.published ?? false,
    public_name: model?.public_name ?? defaultPublicName(upstream, provider.name, models),
    // The server takes up to 100 characters here and 200 as a model name; spread, as it counts
    // code points.
    display_name: model?.display_name ?? [...upstream].slice(0, 100).join(""),
    description: model?.description ?? "",
    prices: model ? draftOf(model) : EMPTY_DRAFT,
    rows: provider.endpoints.map((endpoint) => {
      const served = model?.endpoints.find((e) => e.endpoint_id === endpoint.id);
      return {
        endpoint_id: endpoint.id,
        name: endpoint.name,
        served: model
          ? served !== undefined
          : endpoint.discovered.some((d) => d.upstream_name === upstream),
        upstream_name: served?.upstream_name ?? upstream,
      };
    }),
  };
}

export function ModelDialog({ onClose, ...props }: ModelDialogProps) {
  const create = useCreateModel();
  const update = useUpdateModel();
  const savePrices = useSavePrices();
  // Read once: the lists refresh while the form is being saved.
  const [initial] = useState(() => initialDraft(props));
  const [id, setId] = useState(initial.id);
  const [publicName, setPublicName] = useState(initial.public_name);
  const [displayName, setDisplayName] = useState(initial.display_name);
  const [description, setDescription] = useState(initial.description);
  const [rows, setRows] = useState(initial.rows);
  // `null` until a price is typed: untouched prices are not written back.
  const [prices, setPrices] = useState<PriceDraft | null>(null);
  const shownPrices = prices ?? initial.prices;
  // A global model without all four prices is refused; the server's words show at the prices.
  const [pricesMissing, setPricesMissing] = useState<string>();

  const change = (endpoint: number, patch: Partial<(typeof rows)[number]>) =>
    setRows((all) =>
      all.map((row) => (row.endpoint_id === endpoint ? { ...row, ...patch } : row)),
    );

  async function submit() {
    const endpoints = rows
      .filter((row) => row.served)
      .map(({ endpoint_id, upstream_name }) => ({ endpoint_id, upstream_name }));
    if (endpoints.length === 0) throw new Error("Choose at least one endpoint.");
    const parsed = parsePrices(shownPrices);
    if (!parsed) throw new Error("Correct the marked prices.");
    setPricesMissing(undefined);
    await publishModel(
      { create: create.mutateAsync, update: update.mutateAsync, prices: savePrices.mutateAsync },
      {
        id,
        provider_id: props.provider.id,
        public_name: publicName,
        display_name: displayName,
        description,
        published: initial.published,
        endpoints,
        prices: prices && parsed,
      },
      setId,
    ).catch((error: ApiError) => {
      if (error.detail.code !== "prices_missing") throw error;
      setPricesMissing(error.message);
      throw new Error("Add the missing prices.");
    });
  }

  return (
    <FormDialog
      title={initial.published ? "Edit model" : "Publish model"}
      action={initial.published ? "Save" : "Publish"}
      className="max-w-160"
      onSubmit={submit}
      onClose={onClose}
    >
      <Field label="Public name" help="What clients send as the model.">
        {(control) => (
          <Input
            {...control}
            required
            value={publicName}
            onChange={(event) => setPublicName(event.target.value)}
          />
        )}
      </Field>
      <Field label="Display name">
        {(control) => (
          <Input
            {...control}
            value={displayName}
            onChange={(event) => setDisplayName(event.target.value)}
          />
        )}
      </Field>
      <Field label="Description">
        {(control) => (
          <Input
            {...control}
            value={description}
            onChange={(event) => setDescription(event.target.value)}
          />
        )}
      </Field>
      <fieldset className="flex min-w-0 flex-col gap-3">
        <legend className="mb-1.5 text-label font-medium text-muted">Served by</legend>
        {rows.map((row) => (
          <div key={row.endpoint_id} className="flex flex-col gap-2 rounded-md border p-3">
            <label className="flex cursor-pointer items-center gap-2 font-medium">
              <Checkbox
                checked={row.served}
                onCheckedChange={(checked) =>
                  change(row.endpoint_id, { served: checked === true })
                }
              />
              {row.name}
            </label>
            {row.served && (
              <Field label={`Model name at ${row.name}`}>
                {(control) => (
                  <Input
                    {...control}
                    required
                    value={row.upstream_name}
                    onChange={(event) =>
                      change(row.endpoint_id, { upstream_name: event.target.value })
                    }
                  />
                )}
              </Field>
            )}
          </div>
        ))}
      </fieldset>
      <fieldset className="flex min-w-0 flex-col gap-3">
        <legend className="mb-1.5 text-label font-medium text-muted">
          Prices in USD per 1M tokens
        </legend>
        <div className="flex flex-wrap items-start gap-3">
          {PRICE_FIELDS.map(([field, label]) => (
            <div key={field} className="flex flex-col gap-1.5">
              <span aria-hidden className="text-label text-muted">
                {label}
              </span>
              <PriceInput
                label={`${label} price`}
                value={shownPrices[field]}
                onChange={(value) =>
                  setPrices((typed) => ({ ...(typed ?? initial.prices), [field]: value }))
                }
              />
            </div>
          ))}
        </div>
        {pricesMissing && (
          <p role="alert" className="text-label text-danger">
            {pricesMissing}
          </p>
        )}
        <p className="text-label text-muted">
          An empty field is not priced, 0 is free. {EMBEDDINGS_HINT}
        </p>
      </fieldset>
    </FormDialog>
  );
}
