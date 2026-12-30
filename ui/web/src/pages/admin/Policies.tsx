import type { Policy } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { Card } from "@gatekeeper/shared/components/card";
import { ConfirmButton } from "@gatekeeper/shared/components/confirm-button";
import { Field } from "@gatekeeper/shared/components/field";
import { FormDialog } from "@gatekeeper/shared/components/form-dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import { Switch } from "@gatekeeper/shared/components/switch";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@gatekeeper/shared/components/table";
import { toast } from "@gatekeeper/shared/components/toast";
import type { UseQueryResult } from "@tanstack/react-query";
import { ArrowDown, ArrowUp, Plus } from "lucide-react";
import { useContext, useMemo, useState } from "react";
import { Link, useNavigate, useParams } from "react-router";

import { Loaded } from "../../api/Loaded";
import { useAssignedProviders } from "../../api/assigned";
import type { ApiError } from "../../api/client";
import { useGroups } from "../../api/groups";
import { useModels } from "../../api/models";
import {
  useCreatePolicy,
  useDeletePolicy,
  usePolicies,
  useSavePolicy,
} from "../../api/policies";
import { useProviders } from "../../api/providers";
import { ScopeContext } from "../../api/scope";
import { useUsers } from "../../api/users";
import { Editor } from "../../policy/Editor";
import { TimezoneSelect, browserTimezone } from "../../policy/TimezoneSelect";
import { toCatalog } from "../../policy/catalog";
import { grantsNothing, isSubject } from "../../policy/graph";

/**
 * `catalog` is `undefined` until everything a policy refers to is there. `query` is the one to
 * report: one without data, else a failed one.
 */
function useCatalog() {
  const users = useUsers();
  const groups = useGroups();
  const providers = useProviders();
  const models = useModels();
  const assigned = useAssignedProviders();
  const catalog = useMemo(
    () =>
      users.data && groups.data && providers.data && models.data && assigned.data
        ? toCatalog(users.data, groups.data, providers.data, models.data, assigned.data)
        : undefined,
    [users.data, groups.data, providers.data, models.data, assigned.data],
  );
  const queries: UseQueryResult<unknown, ApiError>[] = [users, groups, providers, models, assigned];
  const query =
    queries.find(({ data }) => data === undefined) ??
    queries.find(({ isError }) => isError) ??
    users;
  return { catalog, query };
}

function NewPolicy({ sort, onClose }: { sort: number; onClose: () => void }) {
  const [name, setName] = useState("");
  const [timezone, setTimezone] = useState(browserTimezone);
  const base = useContext(ScopeContext);
  const create = useCreatePolicy();
  const navigate = useNavigate();

  return (
    <FormDialog
      title="New policy"
      action="Create policy"
      onClose={onClose}
      onSubmit={() => {
        const policy = { name: name.trim(), timezone, enabled: true, sort, blocks: [], edges: [] };
        // Runs only while this form is shown: a late answer must not lead back from another page,
        // perhaps into another tenant.
        return create.mutateAsync(policy, {
          onSuccess: ({ id }) => navigate(`/${base}policies/${id}`),
        });
      }}
    >
      <Field label="Name">
        {(control) => (
          <Input
            autoFocus
            required
            value={name}
            onChange={({ target }) => setName(target.value)}
            {...control}
          />
        )}
      </Field>
      <Field label="Timezone" help="Time windows of the policy are in this timezone.">
        {(control) => (
          <TimezoneSelect className="w-full" value={timezone} onChange={setTimezone} {...control} />
        )}
      </Field>
    </FormDialog>
  );
}

type PolicyListProps = { policies: Policy[]; refresh: () => void };

function PolicyList({ policies, refresh }: PolicyListProps) {
  const base = useContext(ScopeContext);
  const { catalog } = useCatalog();
  const save = useSavePolicy();
  const remove = useDeletePolicy();
  const [creating, setCreating] = useState(false);
  const [saving, setSaving] = useState(false);
  const ordered = policies.toSorted((a, b) => a.sort - b.sort || a.name.localeCompare(b.name));

  async function store(changed: Policy[]) {
    setSaving(true);
    try {
      await Promise.all(changed.map((policy) => save.mutateAsync(policy)));
    } catch (error) {
      toast.error((error as ApiError).message);
      refresh();
    } finally {
      setSaving(false);
    }
  }

  /** Numbers all policies anew, which also settles equal `sort` values. */
  function swap(first: number) {
    const next = ordered.toSpliced(first, 2, ordered[first + 1]!, ordered[first]!);
    void store(
      next.flatMap((policy, sort) => (policy.sort === sort ? [] : [{ ...policy, sort }])),
    );
  }

  return (
    <Page
      title="Policies"
      actions={
        <Button variant="primary" onClick={() => setCreating(true)}>
          <Plus />
          New policy
        </Button>
      }
    >
      <p className="max-w-[72ch] text-muted">
        A policy says who may use which model, when and how fast. If several groups of a user lead
        to the same model, the policies are tried from top to bottom. A user’s own block comes
        before all groups.
      </p>
      {ordered.length === 0 ? (
        <Card>
          <p className="text-muted">There are no policies yet, so nobody can use a model.</p>
        </Card>
      ) : (
        <Card flush>
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Order</TableHead>
                <TableHead>Name</TableHead>
                <TableHead numeric>Users and groups</TableHead>
                <TableHead numeric>Providers</TableHead>
                <TableHead numeric>Models</TableHead>
                <TableHead>Timezone</TableHead>
                <TableHead>Enabled</TableHead>
                <TableHead>
                  <span className="sr-only">Actions</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {ordered.map((policy, i) => {
                const { id, name, blocks, timezone, enabled } = policy;
                const inert = catalog && grantsNothing(policy, catalog).size;
                return (
                  <TableRow key={id}>
                    <TableCell>
                      <Button
                        variant="ghost"
                        size="icon"
                        aria-label={`Move ${name} up`}
                        disabled={i === 0 || saving}
                        onClick={() => swap(i - 1)}
                      >
                        <ArrowUp />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon"
                        aria-label={`Move ${name} down`}
                        disabled={i === ordered.length - 1 || saving}
                        onClick={() => swap(i)}
                      >
                        <ArrowDown />
                      </Button>
                    </TableCell>
                    <TableCell className="whitespace-normal">
                      <Link
                        to={`/${base}policies/${id}`}
                        className="font-medium text-accent hover:underline"
                      >
                        {name}
                      </Link>
                      {inert ? (
                        <Badge
                          tone="warning"
                          className="ml-2"
                          title="Blocks without a complete path from a user or group to a model"
                        >
                          {inert === 1 ? "1 block grants" : `${inert} blocks grant`} nothing
                        </Badge>
                      ) : null}
                    </TableCell>
                    <TableCell numeric>{blocks.filter(isSubject).length}</TableCell>
                    <TableCell numeric>
                      {blocks.filter(({ kind }) => kind === "provider").length}
                    </TableCell>
                    <TableCell numeric>
                      {blocks.filter(({ kind }) => kind === "model").length}
                    </TableCell>
                    <TableCell className="min-w-20 wrap-anywhere whitespace-normal">{timezone}</TableCell>
                    <TableCell>
                      <Switch
                        aria-label={`${name} enabled`}
                        checked={enabled}
                        disabled={saving}
                        onCheckedChange={(next) => void store([{ ...policy, enabled: next }])}
                      />
                    </TableCell>
                    <TableCell className="text-right">
                      <ConfirmButton
                        label="Delete"
                        name={`Delete ${name}`}
                        title={`Delete ${name}?`}
                        description="Everyone who can use a model only through this policy loses access at once."
                        action="Delete policy"
                        onConfirm={() => remove.mutateAsync(id)}
                      />
                    </TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        </Card>
      )}
      {creating && (
        <NewPolicy
          sort={Math.max(-1, ...policies.map((policy) => policy.sort)) + 1}
          onClose={() => setCreating(false)}
        />
      )}
    </Page>
  );
}

function PolicyEditor({ policy }: { policy: Policy }) {
  const { catalog, query } = useCatalog();
  return (
    <Loaded query={query}>
      {() => catalog && <Editor key={policy.id} policy={policy} catalog={catalog} />}
    </Loaded>
  );
}

function PolicyNotFound() {
  const base = useContext(ScopeContext);
  return (
    <Page title="Policy not found">
      <p className="text-muted">
        It may have been deleted.{" "}
        <Link to={`/${base}policies`} className="text-accent hover:underline">
          All policies
        </Link>
      </p>
    </Page>
  );
}

/** The list, or with an `id` in the path the editor of that policy. */
export function Policies() {
  const { id } = useParams();
  const policies = usePolicies();
  return (
    <Loaded query={policies}>
      {(list) => {
        if (id === undefined) {
          return <PolicyList policies={list} refresh={() => void policies.refetch()} />;
        }
        const policy = list.find((p) => p.id === id);
        return policy ? <PolicyEditor policy={policy} /> : <PolicyNotFound />;
      }}
    </Loaded>
  );
}
