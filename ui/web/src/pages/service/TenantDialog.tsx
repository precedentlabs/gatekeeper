import type { Limit, Tenant, TenantUpdate } from "@gatekeeper/shared/api";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { Switch } from "@gatekeeper/shared/components/switch";
import { useState } from "react";
import { useNavigate } from "react-router";

import { useCreateTenant, useUpdateTenant } from "../../api/tenants";
import { EndDateField, endsAt } from "../../end-date/EndDateField";
import { LimitField } from "../../limits/LimitField";

/** What a new tenant starts with. */
const NEW: TenantUpdate = {
  name: "",
  company: "",
  contact: "",
  email: "",
  note: "",
  ends_at: null,
  max_users: "unlimited",
  max_connections: "unlimited",
  max_providers: "unlimited",
  public_only: true,
};

const CONTACT = [
  ["company", "Company"],
  ["contact", "Contact person"],
  ["email", "Email"],
] as const;

/** Each quota with the amount a limited one starts with. */
const QUOTAS = [
  ["max_users", "Users at most", 50],
  ["max_connections", "Connections at most", 100],
  ["max_providers", "Own providers at most", 5],
] as const;

/** The short name proposed for a name, by the rule of `gatekeeper init`. */
const slugOf = (name: string) =>
  name
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean)
    .join("-")
    .slice(0, 32)
    .replace(/-$/, "");

/** What a form changes, out of `tenant`: `suspended` is not part of it, so saving never resumes. */
function termsOf(tenant: TenantUpdate): TenantUpdate {
  const { name, company, contact, email, note, ends_at } = tenant;
  const { max_users, max_connections, max_providers, public_only } = tenant;
  return { name, company, contact, email, note, ends_at, max_users, max_connections, max_providers, public_only };
}

/** Without `tenant`, a new one, whose page opens once it is created. */
export function TenantDialog({ tenant, onClose }: { tenant?: Tenant; onClose: () => void }) {
  const create = useCreateTenant();
  const update = useUpdateTenant(tenant?.slug ?? "");
  const navigate = useNavigate();
  // Only what was edited: another service admin may change the rest while the dialog is open.
  const [edits, setEdits] = useState<Partial<TenantUpdate>>({});
  const [day, setDay] = useState<string>();
  const [typedSlug, setSlug] = useState<string>();
  const stored = tenant ?? NEW;
  const terms = { ...stored, ...edits };
  const slug = typedSlug ?? slugOf(terms.name);
  const set = (edit: Partial<TenantUpdate>) => setEdits((before) => ({ ...before, ...edit }));

  return (
    <FormDialog
      title={tenant ? "Edit tenant" : "New tenant"}
      action={tenant ? "Save" : "Create tenant"}
      className="max-w-150"
      onClose={onClose}
      onSubmit={() => {
        const body = termsOf({ ...terms, ends_at: endsAt(stored.ends_at, day) });
        if (tenant) return update.mutateAsync(body);
        // Runs only while this form is shown: a late answer must not lead away from another tenant.
        return create.mutateAsync(
          { ...body, slug },
          { onSuccess: () => navigate(`/service/tenants/${slug}`) },
        );
      }}
    >
      <Field label="Name">
        {(control) => (
          <Input
            {...control}
            required
            autoFocus
            value={terms.name}
            onChange={(event) => set({ name: event.target.value })}
          />
        )}
      </Field>
      {!tenant && (
        <Field
          label="Short name"
          help={`Part of addresses and of login names, such as ${slug || "acme"}/alice. It cannot be changed later.`}
        >
          {(control) => (
            <Input
              {...control}
              required
              maxLength={32}
              spellCheck={false}
              value={slug}
              onChange={(event) => setSlug(event.target.value)}
            />
          )}
        </Field>
      )}
      <div className="grid gap-4 sm:grid-cols-2">
        {CONTACT.map(([field, label]) => (
          <Field key={field} label={label}>
            {(control) => (
              <Input
                {...control}
                value={terms[field]}
                onChange={(event) => set({ [field]: event.target.value })}
              />
            )}
          </Field>
        ))}
        <EndDateField stored={stored.ends_at} day={day} onChange={setDay} />
      </div>
      <Field label="Note">
        {(control) => (
          <textarea
            {...control}
            rows={3}
            className="w-full rounded-md border bg-inset px-2.5 py-1.5 text-body"
            value={terms.note}
            onChange={(event) => set({ note: event.target.value })}
          />
        )}
      </Field>
      <div className="grid gap-4 sm:grid-cols-2">
        {QUOTAS.map(([field, label, initial]) => (
          <LimitField
            key={field}
            label={label}
            unit="count"
            min={0}
            inherit={false}
            value={terms[field]}
            initial={initial}
            onChange={(value: Limit) => set({ [field]: value })}
          />
        ))}
      </div>
      <Field
        label="Public addresses only"
        help="The tenant's own providers must be at public addresses. Providers of the service are exempt."
      >
        {(control) => (
          <Switch
            {...control}
            checked={terms.public_only}
            onCheckedChange={(public_only) => set({ public_only })}
          />
        )}
      </Field>
    </FormDialog>
  );
}
