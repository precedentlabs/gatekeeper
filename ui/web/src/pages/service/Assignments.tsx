import type { Assignment, AssignmentInput, Model, Provider, Qos } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { formatCount } from "@gatekeeper/shared/format";
import { type ReactNode, useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useModels } from "../../api/models";
import { useProviders } from "../../api/providers";
import { useAssign, useAssignments, useWithdraw } from "../../api/tenants";
import { LimitField } from "../../limits/LimitField";
import { AlertTag, Meter } from "../../limits/Meter";
import { INK, monthlyAmounts, monthlyView } from "../../limits/view";
import { WholeNumberField } from "../../limits/WholeNumberField";
import { QOS_NAMES } from "../../policy/describe";
import { spendsNothing } from "../../policy/graph";

/** The terms of a new assignment. */
const NEW: AssignmentInput = {
  models: "all",
  rpm: "unlimited",
  concurrency: "unlimited",
  budget: "unlimited",
  tokens_in: "unlimited",
  tokens_out: "unlimited",
  class: "normal",
  warn_percent: 80,
};

const RATES = [
  ["rpm", "Requests per minute", 60],
  ["concurrency", "Running at once", 10],
] as const;

/** What the token limits start with. */
const TOKEN_LIMITS = { tokens_in: 10_000_000, tokens_out: 2_000_000 };

/** Each monthly limit with the amount a new one starts with. */
const MONTHLY = [
  ["budget", "Budget per month (USD)", "usd", 100_000_000],
  ["tokens_in", "Input tokens per month", "tokens", TOKEN_LIMITS.tokens_in],
  ["tokens_out", "Output tokens per month", "tokens", TOKEN_LIMITS.tokens_out],
] as const;

type FactProps = { label: string; className?: string; children: ReactNode };

/** A value under its name. */
export function Fact({ label, className, children }: FactProps) {
  return (
    <div className={cn("flex min-w-0 flex-col gap-1", className)}>
      <dt className="text-label text-muted">{label}</dt>
      <dd className="flex flex-col gap-1.5 wrap-anywhere">{children}</dd>
    </div>
  );
}

const covers = ({ models }: AssignmentInput, { id }: Model) =>
  models === "all" || models.includes(id);

/** The provider's published models, and those that `stored` chose though they are not published. */
const offeredOf = (providerId: number, models: Model[], stored: AssignmentInput) =>
  models.filter(
    (model) =>
      model.provider_id === providerId &&
      (model.published || (stored.models !== "all" && covers(stored, model))),
  );

const nameOf = ({ public_name, published }: Model) =>
  published ? public_name : `${public_name} (not published)`;

type FreeModelsProps = {
  terms: AssignmentInput;
  offered: Model[];
  /** Offers to set the token limits. */
  onLimitTokens?: () => void;
};

/** Says which assigned models a budget does not limit: those without a price above 0. */
function FreeModels({ terms, offered, onLimitTokens }: FreeModelsProps) {
  if (terms.budget === "unlimited") return null;
  const free = offered.filter(
    (model) => model.published && covers(terms, model) && spendsNothing(model),
  );
  if (free.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-3 text-label text-warning">
      <p className="min-w-0 wrap-anywhere">
        The budget does not limit {free.map((model) => model.public_name).join(", ")}: no price above
        0.
      </p>
      {onLimitTokens && terms.tokens_in === "unlimited" && terms.tokens_out === "unlimited" && (
        <Button size="small" onClick={onLimitTokens}>
          Set token limits
        </Button>
      )}
    </div>
  );
}

/** One monthly limit and, with a limit, what this month has used of it. */
function Monthly({ assignment, kind }: { assignment: Assignment; kind: (typeof MONTHLY)[number][0] }) {
  const limit = assignment[kind];
  if (limit === "unlimited") return "Unlimited";
  const counted = assignment.monthly.find((monthly) => monthly.kind === kind);
  // Nothing is counted while the tenant is unavailable.
  if (!counted) {
    const { format, unit } = monthlyAmounts(kind);
    return `${format(limit)}${unit}, use not known`;
  }
  const { text, filled, tone, alert } = monthlyView(counted);
  return (
    <>
      <span className={cn(INK[tone])}>{text}</span>
      <Meter filled={filled} tone={tone} />
      {alert && <AlertTag alert={alert} tone={tone} className="self-start" />}
    </>
  );
}

type AssignmentDialogProps = {
  slug: string;
  /** Without it, one of `providers` is assigned. */
  assignment: Assignment | undefined;
  providers: Provider[];
  models: Model[];
  onClose: () => void;
};

function AssignmentDialog({
  slug,
  assignment,
  providers,
  models,
  onClose,
}: AssignmentDialogProps) {
  const assign = useAssign(slug);
  const [picked, setPicked] = useState(providers[0]?.id);
  const providerId = assignment?.provider_id ?? picked!;
  // Only what was edited: another service admin may change the rest while the dialog is open.
  const [edits, setEdits] = useState<Partial<AssignmentInput>>({});
  const [level, setLevel] = useState<string>();
  const stored = assignment ?? NEW;
  const terms = { ...stored, ...edits };
  const offered = offeredOf(providerId, models, stored);
  const set = (edit: Partial<AssignmentInput>) => setEdits((before) => ({ ...before, ...edit }));

  return (
    <FormDialog
      title={assignment ? `Assignment of ${assignment.provider}` : "Assign provider"}
      action={assignment ? "Save" : "Assign"}
      className="max-w-150"
      onClose={onClose}
      onSubmit={async () => {
        if (!assignment && !providers.some(({ id }) => id === providerId)) {
          throw new Error("The provider was assigned or deleted meanwhile. Choose another one.");
        }
        const { models, rpm, concurrency, budget, tokens_in, tokens_out } = terms;
        await assign.mutateAsync({
          provider_id: providerId,
          models,
          rpm,
          concurrency,
          budget,
          tokens_in,
          tokens_out,
          class: terms.class,
          warn_percent: level === undefined ? terms.warn_percent : Number(level),
        });
      }}
    >
      {!assignment && (
        <Field label="Provider">
          {(control) => (
            <Select
              value={String(providerId)}
              onValueChange={(id) => {
                setPicked(Number(id));
                // The chosen models were those of the other one.
                set({ models: "all" });
              }}
            >
              <SelectTrigger {...control} className="min-w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {providers.map((provider) => (
                  <SelectItem key={provider.id} value={String(provider.id)}>
                    {provider.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </Field>
      )}
      <Field label="Models">
        {(control) => (
          <Select
            value={terms.models === "all" ? "all" : "chosen"}
            onValueChange={(mode) =>
              set({
                models:
                  mode === "all" ? "all" : offered.filter((m) => m.published).map(({ id }) => id),
              })
            }
          >
            <SelectTrigger {...control} className="min-w-48">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="all">All published models</SelectItem>
              <SelectItem value="chosen">Chosen models</SelectItem>
            </SelectContent>
          </Select>
        )}
      </Field>
      {terms.models !== "all" && (
        <CheckList
          legend="Chosen models"
          items={offered.map((model) => ({ id: model.id, label: nameOf(model) }))}
          selected={terms.models}
          onChange={(models) => set({ models })}
          empty="The provider has no published model."
        />
      )}
      <div className="grid gap-4 sm:grid-cols-2">
        {RATES.map(([field, label, initial]) => (
          <LimitField
            key={field}
            label={label}
            unit="count"
            inherit={false}
            value={terms[field]}
            initial={initial}
            onChange={(value) => set({ [field]: value })}
          />
        ))}
        {MONTHLY.map(([field, label, unit, initial]) => (
          <LimitField
            key={field}
            label={label}
            unit={unit}
            inherit={false}
            value={terms[field]}
            initial={initial}
            onChange={(value) => set({ [field]: value })}
          />
        ))}
      </div>
      <FreeModels terms={terms} offered={offered} onLimitTokens={() => set(TOKEN_LIMITS)} />
      <Field label="Priority class" help="Who goes first when all endpoints are full.">
        {(control) => (
          <Select value={terms.class} onValueChange={(value: Qos) => set({ class: value })}>
            <SelectTrigger {...control} className="min-w-32">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {Object.entries(QOS_NAMES).map(([qos, label]) => (
                <SelectItem key={qos} value={qos}>
                  {label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      </Field>
      <WholeNumberField
        label="Warning level, percent"
        help="The organization is warned once this much of a monthly limit is used."
        min={1}
        max={99}
        value={level ?? String(terms.warn_percent)}
        onChange={setLevel}
      />
    </FormDialog>
  );
}

type AssignmentListProps = {
  slug: string;
  assignments: Assignment[];
  providers: Provider[];
  models: Model[];
};

function AssignmentList({ slug, assignments, providers, models }: AssignmentListProps) {
  const withdraw = useWithdraw(slug);
  /** The provider whose assignment is edited, or "new". */
  const [editing, setEditing] = useState<number | "new">();
  const open = assignments.find((assignment) => assignment.provider_id === editing);
  // An assignment that someone else withdraws closes its dialog: saving would assign it again.
  if (typeof editing === "number" && !open) setEditing(undefined);
  const free = providers.filter(
    (provider) => !assignments.some((assignment) => assignment.provider_id === provider.id),
  );

  return (
    <Card>
      <CardHeader title="Providers of the service" qualifier="use this month">
        <Button disabled={free.length === 0} onClick={() => setEditing("new")}>
          Assign provider
        </Button>
      </CardHeader>
      {assignments.length === 0 && (
        <p className="text-muted">
          {providers.length === 0
            ? "The service has no providers yet."
            : "None is assigned, so the tenant only has its own providers."}
        </p>
      )}
      <ul className="flex flex-col divide-y">
        {assignments.map((assignment) => {
          const { provider_id, provider } = assignment;
          const offered = offeredOf(provider_id, models, assignment);
          const names = offered.filter((model) => covers(assignment, model)).map(nameOf);
          return (
            <li key={provider_id} className="flex flex-col gap-3 py-4 first:pt-0 last:pb-0">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="min-w-0 font-semibold wrap-anywhere">{provider}</h3>
                <Badge>{QOS_NAMES[assignment.class]} priority</Badge>
                <div className="ml-auto flex gap-2">
                  <Button
                    size="small"
                    aria-label={`Edit assignment of ${provider}`}
                    onClick={() => setEditing(provider_id)}
                  >
                    Edit
                  </Button>
                  <ConfirmButton
                    label="Withdraw"
                    name={`Withdraw ${provider}`}
                    title={`Withdraw ${provider}`}
                    description="Policies keep their blocks, but the models stop working."
                    action="Withdraw"
                    onConfirm={() => withdraw.mutateAsync(provider_id)}
                  />
                </div>
              </div>
              <p className="text-label wrap-anywhere text-muted">
                {assignment.models === "all" ? "All published models" : "Chosen models"}
                {`: ${names.join(", ") || "none"} · warns at ${assignment.warn_percent} %`}
              </p>
              <dl className="grid gap-x-6 gap-y-3 sm:grid-cols-2 lg:grid-cols-5">
                {RATES.map(([field, label]) => {
                  const limit = assignment[field];
                  return (
                    <Fact key={field} label={label}>
                      {limit === "unlimited" ? "Unlimited" : formatCount(limit)}
                    </Fact>
                  );
                })}
                {MONTHLY.map(([kind, label]) => (
                  <Fact key={kind} label={label}>
                    <Monthly assignment={assignment} kind={kind} />
                  </Fact>
                ))}
              </dl>
              <FreeModels terms={assignment} offered={offered} />
            </li>
          );
        })}
      </ul>
      {editing !== undefined && (
        <AssignmentDialog
          slug={slug}
          assignment={open}
          providers={free}
          models={models}
          onClose={() => setEditing(undefined)}
        />
      )}
    </Card>
  );
}

/** The global providers that are assigned to the tenant at `slug`. */
export function Assignments({ slug }: { slug: string }) {
  const assignments = useAssignments(slug);
  const providers = useProviders();
  const models = useModels();
  return (
    <Loaded query={assignments}>
      {(list) => (
        <Loaded query={providers}>
          {(offered) => (
            <Loaded query={models}>
              {(known) => (
                <AssignmentList slug={slug} assignments={list} providers={offered} models={known} />
              )}
            </Loaded>
          )}
        </Loaded>
      )}
    </Loaded>
  );
}
