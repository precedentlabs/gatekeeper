import type { PriceListing } from "@gatekeeper/shared/api";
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
import { usePrices, useSavePrices } from "../../api/prices";
import { EMBEDDINGS_HINT, PriceInput, UnpricedTag } from "./providers/PriceInput";
import {
  type Edits,
  PRICE_FIELDS,
  copyToSiblings,
  draftOf,
  priceChanges,
  rowKey,
} from "./providers/prices";

function PriceTable({ rows }: { rows: PriceListing[] }) {
  const save = useSavePrices();
  const [edits, setEdits] = useState<Edits>({});
  const [provider, setProvider] = useState("all");
  const [search, setSearch] = useState("");

  const published = rows.filter((row) => row.published);
  const providers = new Map(published.map((row) => [row.provider_id, row.provider]));
  const needle = search.trim().toLowerCase();
  // Touched rows stay whatever the filter says: they are what blocks or fails the save.
  const shown = published.filter(
    (row) =>
      edits[rowKey(row)] !== undefined ||
      ((provider === "all" || String(row.provider_id) === provider) &&
        [row.public_name, row.endpoint_name, row.upstream_name].some((text) =>
          text.toLowerCase().includes(needle),
        )),
  );
  const { updates, invalid } = priceChanges(published, edits);
  const detail = save.error?.detail;
  const refused = published.find(
    (row) => row.model_id === detail?.model_id && row.endpoint_id === detail.endpoint_id,
  );
  const refusedKey = refused && rowKey(refused);
  const touched = Object.keys(edits).length > 0;

  /** A refusal is about what was sent, so it goes when that row changes. */
  function change(next: Edits) {
    if (refusedKey && next[refusedKey] !== edits[refusedKey]) save.reset();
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
            {[...providers].map(([id, name]) => (
              <SelectItem key={id} value={String(id)}>
                {name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Input
          type="search"
          aria-label="Filter models"
          placeholder="Filter by model or endpoint"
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
              <TableHead>Endpoint</TableHead>
              {PRICE_FIELDS.map(([field, label]) => (
                <TableHead key={field} numeric>
                  {label}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {shown.map((row) => {
              const key = rowKey(row);
              const draft = edits[key] ?? draftOf(row);
              const wrong = key === refusedKey;
              const siblings = published.filter((r) => r.model_id === row.model_id).length > 1;
              return (
                <TableRow key={key} className={wrong ? "bg-danger/8" : undefined}>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    <p className="flex flex-wrap items-center gap-x-2 font-medium">
                      {row.public_name}
                      {row.unpriced && <UnpricedTag />}
                    </p>
                    <p className="text-label text-muted">{row.provider}</p>
                    {wrong && <p className="text-label text-danger">{save.error!.message}</p>}
                    {siblings && (
                      <Button
                        size="small"
                        className="mt-1 h-auto min-h-7 py-1 text-left whitespace-normal"
                        disabled={save.isPending}
                        aria-label={`Copy to all endpoints of this model: ${row.public_name} on ${row.endpoint_name}`}
                        onClick={() => change(copyToSiblings(published, edits, row))}
                      >
                        Copy to all endpoints of this model
                      </Button>
                    )}
                  </TableCell>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    <p>{row.endpoint_name}</p>
                    <p className="text-label text-muted">{row.upstream_name}</p>
                  </TableCell>
                  {PRICE_FIELDS.map(([field, label]) => (
                    <TableCell key={field} numeric>
                      <PriceInput
                        label={`${label} price of ${row.public_name} on ${row.endpoint_name}`}
                        value={draft[field]}
                        disabled={save.isPending}
                        onChange={(value) =>
                          change({ ...edits, [key]: { ...draft, [field]: value } })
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
  const prices = usePrices();
  return (
    <Page title="Prices">
      <Loaded query={prices}>{(rows) => <PriceTable rows={rows} />}</Loaded>
    </Page>
  );
}
