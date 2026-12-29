import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { ConfirmDialog } from "@gatekeeper/shared/components/confirm-dialog";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { toast } from "@gatekeeper/shared/components/toast";
import { formatCount } from "@gatekeeper/shared/format";
import { useContext, useState } from "react";

import { Loaded } from "../../../api/Loaded";
import { ScopeContext } from "../../../api/scope";
import {
  type Periods,
  previewSettings,
  type Retained,
  useSaveSettings,
  useSettings,
} from "../../../api/settings";

const MIN = 30;
const MAX = 3650;

const PERIODS = [
  {
    days: "audit_retention_days",
    purge: "audit_next_purge",
    label: "Audit log, days",
    noun: "audit entries",
  },
  {
    days: "usage_retention_days",
    purge: "usage_next_purge",
    label: "Request records, days",
    noun: "request records",
  },
] as const;

type RetentionFormProps = { stored: Retained; refetch: () => Promise<Retained> };

function RetentionForm({ stored, refetch }: RetentionFormProps) {
  const [input, setInput] = useState({
    audit_retention_days: String(stored.audit_retention_days),
    usage_retention_days: String(stored.usage_retention_days),
  });
  /** What the server says a shorter period would remove; open while the admin confirms. */
  const [preview, setPreview] = useState<Retained>();
  const [busy, setBusy] = useState(false);
  const save = useSaveSettings();
  const base = useContext(ScopeContext);

  const periods = PERIODS.flatMap((period) => {
    const was = stored[period.days];
    if (was === undefined) return [];
    const text = input[period.days];
    const value = Number(text);
    const ok = /^\d+$/.test(text) && value >= MIN && value <= MAX;
    return [{ ...period, was, text, value, ok }];
  });
  const next = Object.fromEntries(periods.map(({ days, value }) => [days, value])) as Periods;
  const valid = periods.every(({ ok }) => ok);
  const unchanged = periods.every(({ value, was }) => value === was);
  const shortened = periods.filter(({ value, was }) => value < was);

  // Awaited rather than a `mutate` callback: the refetch remounts this form before it would run.
  async function apply({ audit_retention_days, usage_retention_days }: Periods) {
    // Every period is sent, so one that was lengthened meanwhile would be shortened unasked.
    const current = await refetch();
    if (periods.some(({ days, was }) => current[days] !== was)) {
      toast.error("The periods were changed meanwhile. Nothing was saved; check them again.");
      return;
    }
    await save.mutateAsync({ audit_retention_days, usage_retention_days });
    toast.success("Retention saved");
  }

  async function submit() {
    setBusy(true);
    try {
      if (shortened.length === 0) await apply(next);
      else setPreview(await previewSettings(base, next));
    } catch (error) {
      toast.error((error as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <form
      noValidate
      className="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      {periods.map(({ days, purge, label, noun, was, text, value, ok }) => (
        <Field
          key={days}
          label={label}
          error={ok ? undefined : `A whole number from ${MIN} to ${MAX}`}
          help={
            value === was
              ? `The daily purge removes ${noun} older than ${value} days: ${formatCount(stored[purge]!)} at the next one.`
              : value < was
                ? `Shorter than the saved ${was} days: older ${noun} will be removed for good.`
                : `${noun[0]!.toUpperCase()}${noun.slice(1)} will be kept for ${value} days.`
          }
        >
          {(control) => (
            <Input
              {...control}
              type="number"
              inputMode="numeric"
              min={MIN}
              max={MAX}
              className="w-28"
              value={text}
              onChange={(event) => setInput({ ...input, [days]: event.target.value })}
            />
          )}
        </Field>
      ))}
      <div className="flex flex-wrap items-center gap-3">
        <Button type="submit" variant="primary" disabled={!valid || unchanged || busy}>
          Save
        </Button>
        <span className="text-label text-muted">Changes are written to the audit log.</span>
      </div>
      <ConfirmDialog
        open={preview !== undefined}
        onOpenChange={() => setPreview(undefined)}
        title="Shorten retention?"
        action="Shorten retention"
        description={
          preview && (
            <>
              {shortened.map(({ days, purge, noun }) => (
                <span key={days} className="mb-2 block">
                  The next purge removes{" "}
                  <strong className="text-text">{formatCount(preview[purge]!)}</strong> {noun}:
                  everything older than {preview[days]} days.
                </span>
              ))}
              <span className="block">
                The purge runs once a day. Nothing is deleted before it, so until then the longer
                period can be set again.
              </span>
            </>
          )
        }
        onConfirm={() => apply(preview!)}
      />
    </form>
  );
}

export function Retention() {
  const settings = useSettings();
  return (
    <Card>
      <CardHeader title="Retention" />
      <Loaded query={settings}>
        {(stored) => (
          // Saved periods reset the fields.
          <RetentionForm
            key={`${stored.audit_retention_days}/${stored.usage_retention_days}`}
            stored={stored}
            refetch={async () => (await settings.refetch({ throwOnError: true })).data!}
          />
        )}
      </Loaded>
    </Card>
  );
}
