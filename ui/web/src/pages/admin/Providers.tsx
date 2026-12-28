import type { Endpoint, Model, PriceListing, Provider } from "@gatekeeper/shared/api";
import { Button } from "@gatekeeper/shared/components/button";
import { Field } from "@gatekeeper/shared/components/field";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import { useState } from "react";

import { Loaded } from "../../api/Loaded";
import { useModels } from "../../api/models";
import { usePrices } from "../../api/prices";
import { useCreateProvider, useProviders, useUpdateProvider } from "../../api/providers";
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
  const create = useCreateProvider();
  const update = useUpdateProvider();
  const [name, setName] = useState(provider?.name ?? "");
  return (
    <FormDialog
      title={provider ? "Rename provider" : "New provider"}
      action={provider ? "Save" : "Create and add an endpoint"}
      onClose={onClose}
      onSubmit={async () => {
        if (provider) await update.mutateAsync({ id: provider.id, name });
        else onCreated(await create.mutateAsync({ name }));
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
    </FormDialog>
  );
}

type ProviderListProps = {
  providers: Provider[];
  models: Model[];
  prices: PriceListing[];
  onRefresh: () => void;
};

function ProviderList({ providers, models, prices, onRefresh }: ProviderListProps) {
  const discovery = useDiscovery();
  /** `null` creates. */
  const [naming, setNaming] = useState<Provider | null>();
  const [endpointOf, setEndpointOf] = useState<{ provider: Provider; endpoint?: Endpoint }>();
  const [modelOf, setModelOf] = useState<{ providerId: number; target: ModelTarget }>();
  // Looked up by id, so that the dialogs follow the refetched lists. A provider just created is not
  // in them yet, and its endpoint dialog must open as the naming one closes, or the focus is lost.
  const endpointProvider =
    endpointOf && (providers.find((p) => p.id === endpointOf.provider.id) ?? endpointOf.provider);
  const modelProvider = providers.find((p) => p.id === modelOf?.providerId);

  return (
    <Page
      title="Providers"
      actions={
        <>
          <Button onClick={onRefresh}>Refresh</Button>
          <Button variant="primary" onClick={() => setNaming(null)}>
            New provider
          </Button>
        </>
      }
    >
      {providers.length === 0 && (
        <p className="text-muted">
          No providers yet. Add one, give it an endpoint and publish its models.
        </p>
      )}
      {providers.map((provider) => (
        <ProviderCard
          key={provider.id}
          provider={provider}
          models={models.filter((model) => model.provider_id === provider.id)}
          onRename={() => setNaming(provider)}
          onEndpoint={(endpoint) => setEndpointOf({ provider, endpoint })}
          onModel={(target) => setModelOf({ providerId: provider.id, target })}
        />
      ))}
      {naming !== undefined && (
        <ProviderDialog
          provider={naming}
          onCreated={(provider) => setEndpointOf({ provider })}
          onClose={() => setNaming(undefined)}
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
          models={models}
          prices={prices}
          onClose={() => setModelOf(undefined)}
        />
      )}
    </Page>
  );
}

export function Providers() {
  const providers = useProviders();
  const models = useModels();
  const prices = usePrices();
  return (
    <Loaded query={providers}>
      {(list) => (
        <Loaded query={models}>
          {(known) => (
            <Loaded query={prices}>
              {(rows) => (
                <ProviderList
                  providers={list}
                  models={known}
                  prices={rows}
                  onRefresh={() => void providers.refetch()}
                />
              )}
            </Loaded>
          )}
        </Loaded>
      )}
    </Loaded>
  );
}
