import { Badge } from "@gatekeeper/shared/components/badge";
import { Input } from "@gatekeeper/shared/components/input";
import { parseUsd } from "@gatekeeper/shared/money";
import { useId } from "react";

/** Embeddings and rerank produce no output tokens, but an empty output price still flags them. */
export const EMBEDDINGS_HINT =
  "Embeddings and rerank have no output tokens: enter 0 as their output price, or the model shows as unpriced.";

export const UnpricedTag = () => (
  <Badge
    look="tag"
    tone="warning"
    title="No input or output price: the reported cost, and what a budget counts of it, is incomplete"
  >
    unpriced
  </Badge>
);

type PriceInputProps = {
  label: string;
  value: string;
  onChange: (value: string) => void;
  disabled?: boolean;
};

/** One price in USD per 1M tokens; empty is not priced. */
export function PriceInput({ label, value, onChange, disabled }: PriceInputProps) {
  const errorId = useId();
  const parsed = parseUsd(value);
  const error = "error" in parsed ? parsed.error : undefined;
  return (
    <div className="flex flex-col items-end gap-1">
      <Input
        aria-label={label}
        aria-invalid={error !== undefined}
        aria-describedby={error && errorId}
        inputMode="decimal"
        className="w-24 text-right max-xl:w-20"
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      />
      {error && (
        <p id={errorId} className="max-w-28 text-right text-label whitespace-normal text-danger">
          {error}
        </p>
      )}
    </div>
  );
}
