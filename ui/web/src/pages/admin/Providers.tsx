import type {
  AssignedProvider,
  Endpoint,
  Model,
  OnNewHost,
  Provider,
} from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gatekeeper/shared/components/select";
import { Switch } from "@gatekeeper/shared/components/switch";
import type { UseQueryResult } from "@tanstack/react-query";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useAssignedProviders } from "../../api/assigned";
import type { ApiError } from "../../api/client";
import { useModels } from "../../api/models";
import { useCreateProvider, useProviders, useUpdateProvider } from "../../api/providers";
import { useIsService } from "../../api/scope";
import { AssignedCard } from "./providers/AssignedCard";
import { EndpointDialog } from "./providers/EndpointDialog";
import { ModelDialog, type ModelTarget } from "./providers/ModelDialog";
import { ProviderCard, useDiscovery } from "./providers/ProviderCard";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";

/** Without `provider`, a new one. */
function ProviderDialog({
  provider,
  onCreated,
  onClose,
}: {
  provider: Provider | null;
  onCreated: (provider: Provider) => void;
  onClose: () => void;
}) {
  // User tokens are for an organization's own providers only.
  const isOfService = useIsService();
  const create = useCreateProvider();
  const update = useUpdateProvider();
  const [name, setName] = useState(provider?.name ?? "");
  const [perUser, setPerUser] = useState(provider?.per_user_token ?? false);
  const fixed = provider?.tokens_on_new_host ?? null;
  const [choice, setChoice] = useState<OnNewHost>(fixed ?? "delete");
  const choosing = perUser || fixed !== null;
  return (
    <FormDialog
      title={provider ? "Edit provider" : "New provider"}
      action={provider ? "Save" : "Create and add an endpoint"}
      onClose={onClose}
      onSubmit={async () => {
        const tokens_on_new_host = choosing ? choice : null;
        const body = { name, per_user_token: perUser, tokens_on_new_host };
        if (provider) await update.mutateAsync({ ...body, id: provider.id });
        else onCreated(await create.mutateAsync(body));
      }}
    >
      <Field label="Name" help="Models of a provider are served by any of its endpoints.">
        {(control) => (
          <Input
            {...control}
            required
            autoFocus
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        )}
      </Field>
      {!isOfService && (
        <Field
          label="Per-user token required"
          help="Requests carry each user's own token instead of the endpoint's API key. Users without a token do not see the models."
        >
          {(control) => <Switch {...control} checked={perUser} onCheckedChange={setPerUser} />}
        </Field>
      )}
      {choosing && (
        <Field
          label="When an endpoint moves to a new host"
          help={fixed ? "Fixed since the switch was first turned on." : "Cannot be changed later."}
        >
          {(control) => (
            <Select
              value={choice}
              disabled={fixed !== null}
              onValueChange={(value) => setChoice(value as OnNewHost)}
            >
              <SelectTrigger {...control} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="delete">Delete all user tokens</SelectItem>
                <SelectItem value="keep">Keep the user tokens and send them there</SelectItem>
              </SelectContent>
            </Select>
          )}
        </Field>
      )}
    </FormDialog>
  );
}

type ProviderListProps = {
  providers: Provider[];
  models: Model[];
  /** The global ones, shown below the organization's own. */
  assigned: UseQueryResult<AssignedProvider[], ApiError>;
  onRefresh: () => void;
};

function ProviderList({ providers, models, assigned, onRefresh }: ProviderListProps) {
  const discovery = useDiscovery();
  /** `null` creates. */
  const [editing, setEditing] = useState<Provider | null>();
  const [endpointOf, setEndpointOf] = useState<{ provider: Provider; endpoint?: Endpoint }>();
  const [modelOf, setModelOf] = useState<{ providerId: number; target: ModelTarget }>();
  // Looked up by id, so that the dialogs follow the refetched lists. A provider just created is not
  // in them yet, and its endpoint dialog must open as the provider one closes, or the focus is lost.
  const endpointProvider =
    endpointOf && (providers.find((p) => p.id === endpointOf.provider.id) ?? endpointOf.provider);
  const modelProvider = providers.find((p) => p.id === modelOf?.providerId);

  return (
    <Page
      title="Providers"
      actions={
        <>
          <Button onClick={onRefresh}>Refresh</Button>
          <Button variant="primary" onClick={() => setEditing(null)}>
            New provider
          </Button>
        </>
      }
    >
      {providers.length === 0 && assigned.data?.length === 0 && (
        <p className="text-muted">
          No providers yet. Add one, give it an endpoint and publish its models.
        </p>
      )}
      {providers.map((provider) => (
        <ProviderCard
          key={provider.id}
          provider={provider}
          models={models.filter((model) => model.provider_id === provider.id)}
          onEdit={() => setEditing(provider)}
          onEndpoint={(endpoint) => setEndpointOf({ provider, endpoint })}
          onModel={(target) => setModelOf({ providerId: provider.id, target })}
        />
      ))}
      {/* A failure of this list leaves the organization's own providers in place. */}
      <Loaded query={assigned}>
        {(global) =>
          global.map((provider) => <AssignedCard key={provider.id} provider={provider} />)
        }
      </Loaded>
      {editing !== undefined && (
        <ProviderDialog
          provider={editing}
          onCreated={(provider) => setEndpointOf({ provider })}
          onClose={() => setEditing(undefined)}
        />
      )}
      {endpointProvider && (
        <EndpointDialog
          provider={endpointProvider}
          endpoint={endpointOf!.endpoint}
          onCreated={(endpoint) => void discovery.run(endpoint)}
          onClose={() => setEndpointOf(undefined)}
        />
      )}
      {modelProvider && (
        <ModelDialog
          provider={modelProvider}
          target={modelOf!.target}
          models={[
            ...models,
            ...(assigned.data ?? []).flatMap((p) => p.models.filter((model) => model.assigned)),
          ]}
          onClose={() => setModelOf(undefined)}
        />
      )}
    </Page>
  );
}

export function Providers() {
  const providers = useProviders();
  const models = useModels();
  const assigned = useAssignedProviders();
  return (
    <Loaded query={providers}>
      {(list) => (
        <Loaded query={models}>
          {(known) => (
            <ProviderList
              providers={list}
              models={known}
              assigned={assigned}
              onRefresh={() => {
                void providers.refetch();
                void assigned.refetch();
              }}
            />
          )}
        </Loaded>
      )}
    </Loaded>
  );
}
