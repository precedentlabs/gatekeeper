import type { Model, Provider } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { toast } from "@gatekeeper/shared/components/toast";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useModels } from "../../api/models";
import { useSavePrices } from "../../api/prices";
import { useProviders } from "../../api/providers";
import { EMBEDDINGS_HINT, PriceInput, UnpricedTag } from "./providers/PriceInput";
import { type Edits, PRICE_FIELDS, draftOf, priceChanges } from "./providers/prices";

function PriceTable({ models, providers }: { models: Model[]; providers: Provider[] }) {
  const save = useSavePrices();
  const [edits, setEdits] = useState<Edits>({});
  const [provider, setProvider] = useState("all");
  const [search, setSearch] = useState("");

  const published = models.filter((model) => model.published);
  const offering = providers.filter((p) => published.some((model) => model.provider_id === p.id));
  const needle = search.trim().toLowerCase();
  // Touched rows stay whatever the filter says: they are what blocks or fails the save.
  const shown = published.filter(
    (model) =>
      edits[model.id] !== undefined ||
      ((provider === "all" || String(model.provider_id) === provider) &&
        model.public_name.toLowerCase().includes(needle)),
  );
  const { updates, invalid } = priceChanges(published, edits);
  const touched = Object.keys(edits).length > 0;

  /**
   * Whether the refusal is about the row: the model it names or, when prices are missing, a sent
   * one that lacks some.
   */
  const isRefused = (id: number) =>
    save.error?.detail.code === "prices_missing"
      ? save.variables!.some(
          (row) => row.model_id === id && PRICE_FIELDS.some(([field]) => row[field] === null),
        )
      : save.error?.detail.model_id === id;

  /** A refusal is about what was sent, so it goes when that row changes. */
  function change(next: Edits) {
    if (published.some(({ id }) => next[id] !== edits[id] && isRefused(id))) save.reset();
    setEdits(next);
  }

  function discard() {
    setEdits({});
    save.reset();
  }

  function submit() {
    save.mutate(updates, {
      onSuccess: () => {
        setEdits({});
        toast.success("Prices saved");
      },
    });
  }

  return (
    <Card flush>
      <CardHeader title="Published models" qualifier="USD per 1M tokens">
        <Button disabled={!touched || save.isPending} onClick={discard}>
          Discard
        </Button>
        <Button
          variant="primary"
          disabled={updates.length === 0 || invalid > 0 || save.isPending}
          onClick={submit}
        >
          {updates.length > 0 ? `Save ${updates.length} changed` : "Save"}
        </Button>
      </CardHeader>
      <div className="flex flex-wrap items-center gap-2 px-5 pb-3">
        <Select value={provider} onValueChange={setProvider}>
          <SelectTrigger aria-label="Provider" className="min-w-40">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">All providers</SelectItem>
            {offering.map(({ id, name }) => (
              <SelectItem key={id} value={String(id)}>
                {name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Input
          type="search"
          aria-label="Filter models"
          placeholder="Filter by model"
          className="max-w-72"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
        />
      </div>
      {save.error && (
        <p role="alert" className="px-5 pb-3 text-danger">
          {/* Without an answer (status 0) the prices may well have been saved. */}
          {save.error.status !== 0 && "Nothing was saved: "}
          {save.error.message}
        </p>
      )}
      {shown.length === 0 ? (
        <p className="px-5 pb-3 text-muted">
          {published.length === 0 ? "No published models yet." : "No model matches the filter."}
        </p>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Model</TableHead>
              {PRICE_FIELDS.map(([field, label]) => (
                <TableHead key={field} numeric>
                  {label}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {shown.map((model) => {
              const draft = edits[model.id] ?? draftOf(model);
              const wrong = isRefused(model.id);
              return (
                <TableRow key={model.id} className={wrong ? "bg-danger/8" : undefined}>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    <p className="flex flex-wrap items-center gap-x-2 font-medium">
                      {model.public_name}
                      {model.unpriced && <UnpricedTag />}
                    </p>
                    <p className="text-label text-muted">
                      {providers.find((p) => p.id === model.provider_id)?.name}
                    </p>
                    {wrong && <p className="text-label text-danger">{save.error!.message}</p>}
                  </TableCell>
                  {PRICE_FIELDS.map(([field, label]) => (
                    <TableCell key={field} numeric>
                      <PriceInput
                        label={`${label} price of ${model.public_name}`}
                        value={draft[field]}
                        disabled={save.isPending}
                        onChange={(value) =>
                          change({ ...edits, [model.id]: { ...draft, [field]: value } })
                        }
                      />
                    </TableCell>
                  ))}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
      <p className="px-5 pt-3 pb-2 text-label text-muted">
        An empty field is not priced, 0 is free. {EMBEDDINGS_HINT}
      </p>
    </Card>
  );
}

export function Prices() {
  const models = useModels();
  const providers = useProviders();
  return (
    <Page title="Prices">
      <Loaded query={models}>
        {(known) => (
          <Loaded query={providers}>
            {(list) => <PriceTable models={known} providers={list} />}
          </Loaded>
        )}
      </Loaded>
    </Page>
  );
}
