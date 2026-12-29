import type { ProviderToken, TokenCheck } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { toast } from "@gatekeeper/shared/components/toast";
import { formatDate } from "@gatekeeper/shared/format";
import { type FormEvent, useRef, useState } from "react";

import { Loaded } from "../api/Loaded";
import { useCheckToken, useRemoveToken, useSetToken, useTokens } from "../api/tokens";

const VERDICTS = {
  accepted: { show: toast.success, says: "accepts the token" },
  refused: { show: toast.error, says: "refuses the token" },
  unknown: { show: toast.warning, says: "did not say whether it accepts the token" },
} satisfies Record<TokenCheck["outcome"], unknown>;

type TokenFormProps = {
  base: string;
  token: ProviderToken;
  onSaved: (form: HTMLFormElement) => void;
  /** Only where the field was opened to replace a token. */
  onCancel?: () => void;
};

/** The token lives in the input and in the request, and in neither once it is saved. */
function TokenForm({ base, token: { provider_id, provider }, onSaved, onCancel }: TokenFormProps) {
  const set = useSetToken(base);
  const [value, setValue] = useState("");

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    set.mutateAsync({ provider_id, token: value.trim() }).then(
      () => {
        // The mutation keeps what it sent until it is reset.
        set.reset();
        setValue("");
        onSaved(form);
      },
      // The message stands at the field.
      () => {},
    );
  }

  return (
    <form onSubmit={save} className="grid w-full max-w-96 gap-2">
      <Field label={`Token for ${provider}`} error={set.error?.message}>
        {(control) => (
          <Input
            {...control}
            type="password"
            autoComplete="new-password"
            required
            autoFocus={onCancel !== undefined}
            value={value}
            onChange={(event) => setValue(event.target.value)}
          />
        )}
      </Field>
      <div className="flex gap-2">
        <Button
          type="submit"
          size="small"
          aria-label={`Save the token for ${provider}`}
          disabled={set.isPending}
        >
          Save
        </Button>
        {onCancel && (
          <Button size="small" disabled={set.isPending} onClick={onCancel}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}

function TokenRow({ base, own, token }: { base: string; own: boolean; token: ProviderToken }) {
  const { provider_id, provider, has_access, set_at } = token;
  const check = useCheckToken(base);
  const remove = useRemoveToken(base);
  const [replacing, setReplacing] = useState(false);
  const row = useRef<HTMLLIElement>(null);

  /**
   * Puts the focus on the row if it is in `gone`, which is about to disappear, or was dropped
   * already: onto the body, or in a sheet onto its panel.
   */
  function takeFocus(gone: Element) {
    const item = row.current;
    const at = document.activeElement;
    // A save can end seconds later; the page stays where the user has scrolled it.
    if (item && at && (at.contains(item) || gone.contains(at))) item.focus({ preventScroll: true });
  }

  function runCheck() {
    check.mutateAsync(provider_id).then(
      ({ outcome }) => {
        const { show, says } = VERDICTS[outcome];
        show(`${provider} ${says}`);
      },
      (error: Error) => toast.error(`${provider}: ${error.message}`),
    );
  }

  return (
    <li
      ref={row}
      tabIndex={-1}
      className="flex flex-col items-start gap-2 border-t py-3 wrap-anywhere"
    >
      <div className="flex w-full flex-wrap items-center gap-2">
        <span className="font-medium">{provider}</span>
        {set_at === null ? (
          <Badge look="tag" tone="warning">
            token missing
          </Badge>
        ) : (
          <>
            <span className="text-label text-muted">Set {formatDate(set_at)}</span>
            {!replacing && (
              <div className="ml-auto flex gap-2">
                <Button
                  size="small"
                  aria-label={`Check the token for ${provider}`}
                  disabled={check.isPending}
                  onClick={runCheck}
                >
                  Check
                </Button>
                <Button
                  size="small"
                  aria-label={`Replace the token for ${provider}`}
                  onClick={() => setReplacing(true)}
                >
                  Replace
                </Button>
                <ConfirmButton
                  label="Remove"
                  name={`Remove the token for ${provider}`}
                  title="Remove token"
                  description={`Requests to ${provider} are refused until a new token is set.`}
                  action="Remove token"
                  onConfirm={() => remove.mutateAsync(provider_id)}
                />
              </div>
            )}
          </>
        )}
      </div>
      {!has_access && <p className="text-muted">No policy gives access to this provider now.</p>}
      {set_at === null && own && (
        <p className="max-w-[72ch] text-muted">
          {provider} needs your own token. Until you set it, its models are not listed and requests
          to it are refused.
        </p>
      )}
      {(set_at === null || replacing) && (
        <TokenForm
          base={base}
          token={token}
          onSaved={(form) => {
            // A save from the form of a missing token may arrive after Replace was opened.
            if (replacing) setReplacing(false);
            takeFocus(form);
            runCheck();
          }}
          onCancel={
            replacing && set_at !== null
              ? () => {
                  row.current?.focus();
                  setReplacing(false);
                }
              : undefined
          }
        />
      )}
    </li>
  );
}

/**
 * The tokens of one user for the providers that want one: the user's own as a card, another user's
 * as a section of their sheet. Nothing at all where there is no such provider.
 */
export function TokenList({ base, own }: { base: string; own: boolean }) {
  const tokens = useTokens(base);
  if (tokens.isPending || tokens.data?.length === 0) return null;
  const list = (
    <Loaded query={tokens}>
      {(rows) => (
        <ul>
          {rows.map((token) => (
            <TokenRow key={token.provider_id} base={base} own={own} token={token} />
          ))}
        </ul>
      )}
    </Loaded>
  );
  return own ? (
    <Card>
      <CardHeader title="Provider tokens" />
      {list}
    </Card>
  ) : (
    <section className="flex flex-col gap-2">
      <h3 className="font-semibold">Provider tokens</h3>
      {list}
    </section>
  );
}
