import type { Endpoint, Model, Provider } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { Popover, PopoverContent, PopoverTrigger } from "@gatekeeper/shared/components/popover";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { toast } from "@gatekeeper/shared/components/toast";

import { useDeleteModel, useUpdateModel } from "../../../api/models";
import {
  useDeleteEndpoint,
  useDeleteProvider,
  useDiscoverEndpoint,
  useTestEndpoint,
} from "../../../api/providers";
import { useIsService } from "../../../api/scope";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { KINDS } from "./endpoint";
import type { ModelTarget } from "./ModelDialog";
import { UnpricedTag } from "./PriceInput";

/** Runs a discovery and says what came of it. */
export function useDiscovery() {
  const discover = useDiscoverEndpoint();
  return {
    pendingId: discover.isPending ? discover.variables : undefined,
    run: ({ id, name }: Endpoint) =>
      discover.mutateAsync(id).then(
        ({ discovered }) => {
          const count = discovered.length;
          toast.success(`${name}: ${count} ${count === 1 ? "model" : "models"} discovered`);
        },
        (error: Error) => {
          toast.error(`${name}: ${error.message}`);
        },
      ),
  };
}

/** Upstream names found on the provider's endpoints that no model uses, with where they were found. */
function unused(provider: Provider, models: Model[]) {
  const used = new Set(models.flatMap((m) => m.endpoints.map((e) => e.upstream_name)));
  const found = new Map<string, string[]>();
  for (const endpoint of provider.endpoints) {
    for (const { upstream_name } of endpoint.discovered) {
      if (used.has(upstream_name)) continue;
      const at = found.get(upstream_name);
      if (at) at.push(endpoint.name);
      else found.set(upstream_name, [endpoint.name]);
    }
  }
  return [...found];
}

/** Who may use the provider's models but has no token for it, listed on demand. */
function TokensMissing({ provider: { name, tokens_missing } }: { provider: Provider }) {
  const label = `${tokens_missing.length} without a token`;
  return (
    <Popover>
      <PopoverTrigger asChild>
        <button
          type="button"
          className="cursor-pointer rounded-sm"
          aria-label={`${label} for ${name}`}
        >
          <Badge look="tag" tone="warning">
            {label}
          </Badge>
        </button>
      </PopoverTrigger>
      <PopoverContent aria-label={`Without a token for ${name}`}>
        <ul>
          {tokens_missing.map(({ user_id, username }) => (
            <li key={user_id} className="px-2 py-1.5">
              {username}
            </li>
          ))}
        </ul>
      </PopoverContent>
    </Popover>
  );
}

type ProviderCardProps = {
  provider: Provider;
  /** This provider's models. */
  models: Model[];
  onEdit: () => void;
  onEndpoint: (endpoint?: Endpoint) => void;
  onModel: (target: ModelTarget) => void;
};

export function ProviderCard({
  provider,
  models,
  onEdit,
  onEndpoint,
  onModel,
}: ProviderCardProps) {
  const removeProvider = useDeleteProvider();
  const removeEndpoint = useDeleteEndpoint();
  const removeModel = useDeleteModel();
  const updateModel = useUpdateModel();
  const test = useTestEndpoint();
  const discovery = useDiscovery();
  const discovered = unused(provider, models);
  const isOfService = useIsService();

  function runTest({ id, name }: Endpoint) {
    test.mutateAsync(id).then(
      ({ reachable, status, duration_ms }) => {
        if (!reachable) toast.error(`${name} did not answer (${duration_ms} ms)`);
        else {
          const show = status !== null && status >= 400 ? toast.warning : toast.success;
          show(`${name} answered ${status} in ${duration_ms} ms`);
        }
      },
      (error: Error) => toast.error(`${name}: ${error.message}`),
    );
  }

  const unpublish = ({ id, public_name, display_name, description, endpoints }: Model) =>
    updateModel.mutateAsync({
      id,
      public_name,
      display_name,
      description,
      published: false,
      endpoints,
    });

  return (
    <Card flush aria-label={provider.name}>
      <CardHeader
        title={provider.name}
        qualifier={
          <span className="inline-flex gap-1.5">
            {provider.per_user_token && <Badge tone="accent">per-user tokens</Badge>}
            {provider.tokens_missing.length > 0 && <TokensMissing provider={provider} />}
            {provider.waiting > 0 && (
              <Badge look="tag" tone="warning" title="Requests waiting for a free endpoint">
                {provider.waiting} waiting
              </Badge>
            )}
          </span>
        }
      >
        <Button size="small" onClick={() => onEndpoint()}>
          Add endpoint
        </Button>
        <Button size="small" aria-label={`Edit provider ${provider.name}`} onClick={onEdit}>
          Edit
        </Button>
        <ConfirmButton
          label="Delete"
          name={`Delete provider ${provider.name}`}
          title="Delete provider"
          description={`${provider.name} with its endpoints, ${isOfService ? "models and prices" : "models, prices and policy blocks"} is removed.`}
          action="Delete provider"
          onConfirm={() => removeProvider.mutateAsync(provider.id)}
        />
      </CardHeader>

      {provider.endpoints.length === 0 ? (
        <p className="px-5 pb-3 text-muted">Add an endpoint to discover its models.</p>
      ) : (
        <Table aria-label={`Endpoints of ${provider.name}`}>
          <TableHeader>
            <TableRow>
              <TableHead>Endpoint</TableHead>
              <TableHead>Status</TableHead>
              <TableHead numeric>Running</TableHead>
              <TableHead numeric>Priority</TableHead>
              <TableHead numeric>Weight</TableHead>
              <TableHead>API key</TableHead>
              <TableHead>
                <span className="sr-only">Actions</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {provider.endpoints.map((endpoint) => (
              <TableRow key={endpoint.id}>
                <TableCell className="min-w-28 wrap-anywhere whitespace-normal">
                  <p className="font-medium">
                    {endpoint.name}{" "}
                    <span className="font-normal text-muted">{KINDS[endpoint.kind].label}</span>
                  </p>
                  <p className="text-label text-muted">{endpoint.base_url}</p>
                </TableCell>
                <TableCell>
                  {!endpoint.enabled ? (
                    <Badge>disabled</Badge>
                  ) : (
                    <Badge look="tag" tone={endpoint.health === "healthy" ? "success" : "danger"}>
                      {endpoint.health}
                    </Badge>
                  )}
                </TableCell>
                <TableCell numeric>
                  {endpoint.running}
                  {endpoint.max_running !== null && (
                    <span className="text-muted"> of {endpoint.max_running}</span>
                  )}
                </TableCell>
                <TableCell numeric>{endpoint.priority}</TableCell>
                <TableCell numeric>{endpoint.weight}</TableCell>
                <TableCell className="text-muted">
                  {endpoint.has_api_key ? "stored" : "none"}
                </TableCell>
                <TableCell>
                  <div className="flex justify-end gap-2">
                    <Button
                      size="small"
                      aria-label={`Test ${endpoint.name}`}
                      disabled={test.isPending && test.variables === endpoint.id}
                      onClick={() => runTest(endpoint)}
                    >
                      Test
                    </Button>
                    <Button
                      size="small"
                      aria-label={`Discover models of ${endpoint.name}`}
                      disabled={discovery.pendingId === endpoint.id}
                      onClick={() => void discovery.run(endpoint)}
                    >
                      Discover
                    </Button>
                    <Button
                      size="small"
                      aria-label={`Edit ${endpoint.name}`}
                      onClick={() => onEndpoint(endpoint)}
                    >
                      Edit
                    </Button>
                    <ConfirmButton
                      label="Delete"
                      name={`Delete endpoint ${endpoint.name}`}
                      title="Delete endpoint"
                      description={`${endpoint.name} leaves every model it serves.`}
                      action="Delete endpoint"
                      onConfirm={() => removeEndpoint.mutateAsync(endpoint.id)}
                    />
                  </div>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}

      {models.length + discovered.length > 0 && (
        <>
          <h3 className="mt-4 mb-2.5 border-t px-5 pt-3 font-semibold">Models</h3>
          <Table aria-label={`Models of ${provider.name}`}>
            <TableHeader>
              <TableRow>
                <TableHead>Model</TableHead>
                <TableHead>Served by</TableHead>
                <TableHead>State</TableHead>
                <TableHead>
                  <span className="sr-only">Actions</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {models.map((model) => (
                <TableRow key={model.id}>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    <p className="font-medium">{model.public_name}</p>
                    <p className="text-label text-muted">{model.display_name}</p>
                  </TableCell>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">
                    {model.endpoints.map((served) => (
                      <p key={served.endpoint_id} className="text-label">
                        {provider.endpoints.find((e) => e.id === served.endpoint_id)?.name}
                        <span className="text-muted"> as {served.upstream_name}</span>
                      </p>
                    ))}
                  </TableCell>
                  <TableCell>
                    <div className="flex gap-1.5">
                      <Badge tone={model.published ? "success" : "neutral"}>
                        {model.published ? "published" : "not published"}
                      </Badge>
                      {model.unpriced && <UnpricedTag />}
                    </div>
                  </TableCell>
                  <TableCell>
                    <div className="flex justify-end gap-2">
                      <Button
                        size="small"
                        aria-label={`${model.published ? "Edit" : "Publish"} ${model.public_name}`}
                        onClick={() => onModel({ model })}
                      >
                        {model.published ? "Edit" : "Publish"}
                      </Button>
                      {model.published && (
                        <ConfirmButton
                          label="Unpublish"
                          name={`Unpublish ${model.public_name}`}
                          title="Unpublish model"
                          description={`Nobody can use ${model.public_name} until it is published again. Its prices are kept.`}
                          action="Unpublish"
                          onConfirm={() => unpublish(model)}
                        />
                      )}
                      <ConfirmButton
                        label="Delete"
                        name={`Delete model ${model.public_name}`}
                        title="Delete model"
                        description={`${model.public_name}${isOfService ? " and its prices" : ", its prices and its policy blocks"} are removed.`}
                        action="Delete model"
                        onConfirm={() => removeModel.mutateAsync(model.id)}
                      />
                    </div>
                  </TableCell>
                </TableRow>
              ))}
              {discovered.map(([upstream, at]) => (
                <TableRow key={upstream}>
                  <TableCell className="min-w-36 wrap-anywhere whitespace-normal">{upstream}</TableCell>
                  <TableCell className="text-label">{at.join(", ")}</TableCell>
                  <TableCell>
                    <Badge tone="accent">discovered</Badge>
                  </TableCell>
                  <TableCell numeric>
                    <Button
                      size="small"
                      aria-label={`Publish ${upstream}`}
                      onClick={() => onModel({ upstream })}
                    >
                      Publish
                    </Button>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </>
      )}
    </Card>
  );
}
