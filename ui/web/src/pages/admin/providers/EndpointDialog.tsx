import type { AuthStyle, Endpoint, Kind, OnNewHost, Provider } from "@gatekeeper/shared/api";
import { Checkbox } from "@gatekeeper/shared/components/checkbox";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { Switch } from "@gatekeeper/shared/components/switch";
import { useState } from "react";

import { useCreateEndpoint, useUpdateEndpoint } from "../../../api/providers";
import { CheckList } from "@gatekeeper/shared/components/check-list";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import {
  APIS,
  KINDS,
  changesOrigin,
  formOf,
  isNewHost,
  newForm,
  toUpdate,
  withKey,
  withKind,
} from "./endpoint";

const NEW_HOST: Record<OnNewHost, (provider: string) => string> = {
  delete: (provider) =>
    `This is a new host. All stored user tokens of ${provider}, if any, are deleted when you save.`,
  keep: (provider) => `This is a new host. Stored user tokens of ${provider} will be sent to it.`,
};

type EndpointDialogProps = {
  provider: Provider;
  /** Without one, a new endpoint. */
  endpoint?: Endpoint;
  onCreated: (endpoint: Endpoint) => void;
  onClose: () => void;
};

export function EndpointDialog({ provider, endpoint, onCreated, onClose }: EndpointDialogProps) {
  const create = useCreateEndpoint();
  const update = useUpdateEndpoint();
  const [form, setForm] = useState(() =>
    endpoint
      ? formOf(endpoint)
      : newForm("openai", provider.endpoints.length === 0 ? provider.name : ""),
  );
  const stored = endpoint?.has_api_key ?? false;
  const moved = !!endpoint?.has_api_key && changesOrigin(endpoint.base_url, form.base_url);
  // The stored choice counts, not the switch: tokens stay stored while it is off.
  const onNewHost = isNewHost(provider, form.base_url) && provider.tokens_on_new_host;

  const text = (field: "name" | "base_url" | "priority" | "weight" | "max_running") => ({
    value: form[field],
    onChange: (event: { target: { value: string } }) =>
      setForm({ ...form, [field]: event.target.value }),
  });

  async function submit() {
    if (form.apis.length === 0) throw new Error("Choose at least one API.");
    const body = toUpdate(form);
    if (endpoint) await update.mutateAsync({ ...body, id: endpoint.id });
    else onCreated(await create.mutateAsync({ ...body, provider_id: provider.id }));
  }

  return (
    <FormDialog
      title={endpoint ? `Edit ${endpoint.name}` : `New endpoint of ${provider.name}`}
      action={endpoint ? "Save" : "Add and discover models"}
      className="max-w-160"
      onSubmit={submit}
      onClose={onClose}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <Field label="Kind">
          {(control) => (
            <Select
              value={form.kind}
              onValueChange={(kind) => setForm(withKind(form, kind as Kind, stored))}
            >
              <SelectTrigger {...control} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {Object.entries(KINDS).map(([kind, { label }]) => (
                  <SelectItem key={kind} value={kind}>
                    {label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
        </Field>
        <Field label="Name">{(control) => <Input {...control} required {...text("name")} />}</Field>
      </div>
      <Field
        label="Base URL"
        help={
          onNewHost ? (
            <span role="alert" className="text-warning">
              {NEW_HOST[onNewHost](provider.name)}
            </span>
          ) : (
            "Including /v1. Plain http is allowed for local servers."
          )
        }
      >
        {(control) => (
          <Input
            {...control}
            required
            type="url"
            pattern="https?://.*"
            placeholder="http://host:8000/v1"
            {...text("base_url")}
          />
        )}
      </Field>
      <div className="grid gap-4 sm:grid-cols-2">
        <Field
          label="API key"
          help={
            moved
              ? "The stored key was entered for another scheme, host or port. Enter it again or remove it."
              : provider.per_user_token
                ? "Only for discovering models and for Test. Requests carry each user's own token."
                : stored
                  ? "A key is stored. Leave empty to keep it."
                  : "Stored encrypted and never shown."
          }
        >
          {(control) => (
            <Input
              {...control}
              type="password"
              autoComplete="new-password"
              placeholder={stored && !moved ? "stored" : ""}
              required={moved}
              disabled={form.remove_key}
              value={form.api_key}
              onChange={(event) => setForm(withKey(form, { api_key: event.target.value }, stored))}
            />
          )}
        </Field>
        <Field
          label="Authentication"
          help={
            provider.per_user_token && form.auth_style === "none"
              ? "Without authentication no user token is sent."
              : undefined
          }
        >
          {(control) => (
            <Select
              value={form.auth_style}
              onValueChange={(auth) => setForm({ ...form, auth_style: auth as AuthStyle })}
            >
              <SelectTrigger {...control} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="bearer">Bearer token</SelectItem>
                <SelectItem value="x-api-key">x-api-key header</SelectItem>
                <SelectItem value="none">None</SelectItem>
              </SelectContent>
            </Select>
          )}
        </Field>
      </div>
      {stored && (
        <label className="flex cursor-pointer items-center gap-2">
          <Checkbox
            checked={form.remove_key}
            onCheckedChange={(checked) =>
              setForm(withKey(form, { api_key: "", remove_key: checked === true }, stored))
            }
          />
          Remove the stored key
        </label>
      )}
      <CheckList
        legend="APIs it serves"
        items={APIS.map((api) => ({ id: api, label: api }))}
        selected={form.apis}
        onChange={(apis) => setForm({ ...form, apis })}
      />
      <div className="grid gap-4 sm:grid-cols-3">
        <Field
          label="Priority"
          help="0 is tried first. A higher number is used only when the lower ones are down."
        >
          {(control) => (
            <Input {...control} required type="number" min={0} step={1} {...text("priority")} />
          )}
        </Field>
        <Field
          label="Weight"
          help="Share among endpoints of one priority: 2 takes twice as many requests as 1."
        >
          {(control) => (
            <Input {...control} required type="number" min={1} step={1} {...text("weight")} />
          )}
        </Field>
        <Field
          label="Maximum running requests"
          help="Requests this endpoint serves at once. More wait in a queue by priority class for up to 30 s. Empty is unlimited."
        >
          {(control) => (
            <Input {...control} type="number" min={1} step={1} {...text("max_running")} />
          )}
        </Field>
      </div>
      <label className="flex cursor-pointer items-center gap-2">
        <Switch
          checked={form.enabled}
          onCheckedChange={(enabled) => setForm({ ...form, enabled })}
        />
        Enabled
      </label>
    </FormDialog>
  );
}
