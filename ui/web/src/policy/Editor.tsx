import type { BlockTarget, Policy } from "@gatekeeper/shared/api";
import { Badge } from "@gatekeeper/shared/components/badge";
import { Button } from "@gatekeeper/shared/components/button";
import { ConfirmDialog } from "@gatekeeper/shared/components/confirm-dialog";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@gatekeeper/shared/components/dialog";
import { Input } from "@gatekeeper/shared/components/input";
import { Page } from "@gatekeeper/shared/components/page";
import { Switch } from "@gatekeeper/shared/components/switch";
import { toast } from "@gatekeeper/shared/components/toast";
import { ReactFlowProvider, useReactFlow } from "@xyflow/react";
import { ArrowLeft, WandSparkles } from "lucide-react";
import {
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { flushSync } from "react-dom";
import { Link, useBeforeUnload, useBlocker } from "react-router";

import { ApiError } from "../api/client";
import { usePolicies, useSavePolicy } from "../api/policies";
import { ScopeContext } from "../api/scope";
import { Canvas, FIT_VIEW } from "./Canvas";
import type { Catalog } from "./catalog";
import { grantsNothing, idleBudgets } from "./graph";
import { Palette } from "./Palette";
import { SidePanel } from "./SidePanel";
import {
  addBlock,
  addLink,
  changeSettings,
  freePosition,
  newBlockId,
  removeBlock,
  removeLink,
  select,
  toPolicy,
  useDraft,
  useGraph,
} from "./store";
import { tidy } from "./tidy";
import { TimezoneSelect } from "./TimezoneSelect";

type QuestionProps = {
  open: boolean;
  title: string;
  description: string;
  onCancel: () => void;
  /** The buttons after "Keep editing". */
  children: ReactNode;
};

/** Asks what to do with unsaved changes. */
function Question({ open, title, description, onCancel, children }: QuestionProps) {
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onCancel()}>
      <DialogContent role="alertdialog">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
        <DialogFooter>
          <Button onClick={onCancel}>Keep editing</Button>
          {children}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** A failed save; it is over as soon as the content is no longer the refused one. */
type Failure = { message: string; block: string | undefined; content: string };

type EditorProps = { policy: Policy; catalog: Catalog };

function EditorPage({ policy, catalog }: EditorProps) {
  const { base, draft, dirty, refused, content, edit, load, setBase } = useDraft(policy);
  const policies = usePolicies();
  const save = useSavePolicy();
  const scope = useContext(ScopeContext);
  const { fitView } = useReactFlow();
  const [failure, setFailure] = useState<Failure>();
  const [conflict, setConflict] = useState(false);
  const [discarding, setDiscarding] = useState(false);

  const graph = useGraph(draft);
  const inert = useMemo(() => grantsNothing(graph, catalog), [graph, catalog]);
  const idle = useMemo(() => idleBudgets(graph, catalog), [graph, catalog]);
  const panelRef = useRef<HTMLElement>(null);
  /** The token limit fields of the open side panel. */
  const tokenLimits = useRef<HTMLDivElement>(null);
  const openTokenLimits = useCallback((id: string) => {
    // The panel has to be there before its field can take the focus.
    flushSync(() => edit((d) => select(d, id)));
    tokenLimits.current!.querySelector("button")!.focus();
  }, []);
  const selected = draft.nodes.filter((node) => node.selected);
  const open = selected.length === 1 ? selected[0] : undefined;
  const refusal = failure?.content === content ? failure : undefined;
  const isNamed = draft.name.trim() !== "";

  // For blocks that were loaded, also over an empty canvas. The first one that is dropped there
  // stays under the pointer instead.
  const isEmpty = draft.nodes.length === 0;
  useEffect(() => {
    if (!isEmpty && !dirty) void fitView(FIT_VIEW);
  }, [isEmpty]);

  const blocker = useBlocker(dirty);
  useBeforeUnload(
    useCallback((event: BeforeUnloadEvent) => dirty && event.preventDefault(), [dirty]),
  );

  function report(error: unknown) {
    const { message, detail } = error as ApiError;
    setFailure({ message, block: detail.block_id, content });
    if (detail.block_id) edit((d) => select(d, detail.block_id!));
  }

  async function store(over: Policy) {
    setFailure(undefined);
    if (refused) {
      flushSync(() => edit((d) => select(d, refused)));
      const input = panelRef.current!.querySelector<HTMLInputElement>("input:invalid")!;
      input.scrollIntoView({ block: "nearest" });
      input.reportValidity();
      input.focus();
      return;
    }
    const sent = toPolicy(draft, over);
    try {
      const { version } = await save.mutateAsync(sent);
      // Not the answer itself: the server may round a position.
      setBase({ ...sent, version });
      toast.success("Policy saved");
    } catch (error) {
      if ((error as ApiError).detail.code === "policy_changed") setConflict(true);
      else report(error);
    }
  }

  /** Settles a conflict with the policy as it is on the server now. */
  async function settle(use: (latest: Policy) => void) {
    setConflict(false);
    try {
      const { data } = await policies.refetch({ throwOnError: true });
      const latest = data?.find(({ id }) => id === base.id);
      // Without one the page already says that the policy is gone.
      if (latest) use(latest);
    } catch (error) {
      report(error);
    }
  }

  const add = useCallback(
    (target: BlockTarget) => {
      const id = newBlockId();
      edit((d) => select(addBlock(d, id, target, freePosition(d, target), catalog), id));
    },
    [catalog],
  );
  const changeTimezone = useCallback((timezone: string) => edit((d) => ({ ...d, timezone })), []);

  return (
    <Page
      title={draft.name.trim() || "Unnamed policy"}
      actions={
        <>
          {dirty && <Badge tone="warning">unsaved changes</Badge>}
          <Button asChild variant="ghost">
            <Link to={`/${scope}policies`}>
              <ArrowLeft />
              All policies
            </Link>
          </Button>
          <Button disabled={!dirty || save.isPending} onClick={() => setDiscarding(true)}>
            Discard
          </Button>
          <Button
            variant="primary"
            disabled={!dirty || !isNamed}
            // Not `disabled` while pending: that would drop the focus, and with it the way back
            // from the conflict dialog.
            aria-disabled={save.isPending}
            aria-busy={save.isPending}
            className="aria-disabled:opacity-45"
            onClick={() => {
              if (!save.isPending) void store(base);
            }}
          >
            Save
          </Button>
        </>
      }
    >
      <section
        aria-label="Policy editor"
        data-fills
        // An edit during a save would be neither in it nor in its answer.
        inert={save.isPending}
        className="-mb-10 flex min-h-120 flex-[1_1_0px] flex-col overflow-hidden rounded-xl border bg-surface max-md:mb-0 max-md:flex-none"
      >
        <div className="flex flex-wrap items-center gap-x-5 gap-y-2 border-b px-3 py-2">
          <label className="flex items-center gap-2 text-label font-medium text-muted">
            Name
            <Input
              className="w-52 font-normal text-text"
              value={draft.name}
              aria-invalid={!isNamed}
              onChange={({ target }) => edit((d) => ({ ...d, name: target.value }))}
            />
          </label>
          <label className="flex items-center gap-2 text-label font-medium text-muted">
            Timezone
            <TimezoneSelect
              className="text-text"
              value={draft.timezone}
              onChange={changeTimezone}
            />
          </label>
          <label className="flex items-center gap-2 text-label font-medium text-muted">
            Enabled
            <Switch
              checked={draft.enabled}
              onCheckedChange={(enabled) => edit((d) => ({ ...d, enabled }))}
            />
          </label>
          <Button
            className="ml-auto"
            disabled={draft.nodes.length === 0}
            onClick={() => {
              edit(tidy);
              void fitView(FIT_VIEW);
            }}
          >
            <WandSparkles />
            Tidy
          </Button>
        </div>
        {refusal && (
          <p role="alert" className="border-b border-danger/35 bg-danger/8 px-4 py-2 text-danger">
            Not saved. {refusal.message}
          </p>
        )}
        <div className="flex min-h-0 flex-1 max-md:flex-col">
          <Palette
            graph={graph}
            catalog={catalog}
            onAdd={add}
            // Narrow windows have no room for both side columns.
            className={open && "md:max-xl:hidden"}
          />
          <Canvas
            draft={draft}
            graph={graph}
            catalog={catalog}
            inert={inert}
            idle={idle}
            onTokenLimits={openTokenLimits}
            refused={refusal?.block}
            open={open}
            edit={edit}
          />
          {open && (
            <SidePanel
              key={open.id}
              panelRef={panelRef}
              block={open.data.block}
              graph={graph}
              catalog={catalog}
              timezone={draft.timezone}
              missing={inert.get(open.id)}
              tokenLimits={tokenLimits}
              refused={open.data.refused}
              onSettings={(settings, refusedLimits) =>
                edit((d) => changeSettings(d, open.id, settings, refusedLimits))
              }
              onLink={(link) => edit((d) => addLink(d, link))}
              onUnlink={(link) => edit((d) => removeLink(d, link))}
              onRemove={() => edit((d) => removeBlock(d, open.id))}
              onClose={() => edit((d) => select(d, null))}
            />
          )}
        </div>
      </section>

      <ConfirmDialog
        open={discarding}
        onOpenChange={setDiscarding}
        title="Discard your changes?"
        description="The policy goes back to how it was last saved."
        action="Discard changes"
        onConfirm={async () => load(base)}
      />
      <Question
        open={blocker.state === "blocked"}
        title="Leave without saving?"
        description="Your changes to this policy are lost."
        onCancel={() => blocker.reset?.()}
      >
        <Button variant="danger" onClick={() => blocker.proceed?.()}>
          Leave
        </Button>
      </Question>
      <Question
        open={conflict}
        title="Someone else changed this policy"
        description="Reload shows their version and drops your changes. Overwrite saves yours and drops theirs."
        onCancel={() => setConflict(false)}
      >
        <Button variant="danger" onClick={() => void settle(load)}>
          Reload
        </Button>
        <Button variant="danger" onClick={() => void settle((latest) => void store(latest))}>
          Overwrite
        </Button>
      </Question>
    </Page>
  );
}

/** The visual editor of one policy. Mount it with the policy's id as `key`. */
export function Editor(props: EditorProps) {
  return (
    <ReactFlowProvider>
      <EditorPage {...props} />
    </ReactFlowProvider>
  );
}
