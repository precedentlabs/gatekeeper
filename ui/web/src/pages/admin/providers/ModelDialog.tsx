import type { Model, PriceListing, Provider } from "@gatekeeper/shared/api";
import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { useState } from "react";

import type { ApiError } from "../../../api/client";
import { useCreateModel, useUpdateModel } from "../../../api/models";
import { useSavePrices } from "../../../api/prices";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { EMBEDDINGS_HINT, PriceInput } from "./PriceInput";
import { EMPTY_DRAFT, PRICE_FIELDS, draftOf, parsePrices, rowKey } from "./prices";
import { type ModelDraft, type ModelWrites, publishModel } from "./publish";

/** A discovered model to publish, or a model that exists. */
export type ModelTarget = { upstream: string } | { model: Model };

type ModelDialogProps = {
  provider: Provider;
  target: ModelTarget;
  /** For the default name. */
  models: Model[];
  prices: PriceListing[];
  onClose: () => void;
};

/** The upstream name, or `<provider>/<name>` when another model has it. */
const defaultPublicName = (upstream: string, provider: string, models: Model[]) =>
  models.some((model) => model.public_name === upstream) ? `${provider}/${upstream}` : upstream;

function initialDraft({ provider, target, models, prices }: Omit<ModelDialogProps, "onClose">) {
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
    rows: provider.endpoints.map((endpoint) => {
      const served = model?.endpoints.find((e) => e.endpoint_id === endpoint.id);
      const listing =
        model && prices.find((l) => rowKey(l) === `${model.id}/${endpoint.id}`);
      return {
        endpoint_id: endpoint.id,
        name: endpoint.name,
        served: model
          ? served !== undefined
          : endpoint.discovered.some((d) => d.upstream_name === upstream),
        upstream_name: served?.upstream_name ?? upstream,
        prices: listing ? draftOf(listing) : EMPTY_DRAFT,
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

  const change = (endpoint: number, patch: Partial<(typeof rows)[number]>) =>
    setRows((all) =>
      all.map((row) => (row.endpoint_id === endpoint ? { ...row, ...patch } : row)),
    );

  async function submit() {
    const endpoints: ModelDraft["endpoints"] = rows
      .filter((row) => row.served)
      .map((row) => {
        const parsed = parsePrices(row.prices);
        if (!parsed) throw new Error("Correct the marked prices.");
        return { endpoint_id: row.endpoint_id, upstream_name: row.upstream_name, ...parsed };
      });
    if (endpoints.length === 0) throw new Error("Choose at least one endpoint.");
    const prices: ModelWrites["prices"] = (sent) =>
      savePrices.mutateAsync(sent).catch((error: ApiError) => {
        const refused = rows.find((row) => row.endpoint_id === error.detail.endpoint_id);
        throw refused ? new Error(`${refused.name}: ${error.message}`) : error;
      });
    await publishModel(
      { create: create.mutateAsync, update: update.mutateAsync, prices },
      {
        id,
        provider_id: props.provider.id,
        public_name: publicName,
        display_name: displayName,
        description,
        published: initial.published,
        endpoints,
      },
      setId,
    );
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
        <legend className="mb-1.5 text-label font-medium text-muted">
          Served by, with prices in USD per 1M tokens
        </legend>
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
              <>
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
                <div className="flex flex-wrap items-start gap-3">
                  {PRICE_FIELDS.map(([field, label]) => (
                    <div key={field} className="flex flex-col gap-1.5">
                      <span aria-hidden className="text-label text-muted">
                        {label}
                      </span>
                      <PriceInput
                        label={`${label} price on ${row.name}`}
                        value={row.prices[field]}
                        onChange={(value) =>
                          change(row.endpoint_id, { prices: { ...row.prices, [field]: value } })
                        }
                      />
                    </div>
                  ))}
                </div>
              </>
            )}
          </div>
        ))}
        <p className="text-label text-muted">
          An empty field is not priced, 0 is free. {EMBEDDINGS_HINT}
        </p>
      </fieldset>
    </FormDialog>
  );
}
