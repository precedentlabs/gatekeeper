import { Card, CardHeader } from "@gatekeeper/shared/components/card";
import { CopyButton } from "@gatekeeper/shared/components/copy-button";
import { Page } from "@gatekeeper/shared/components/page";

import { agentSkill, snippets } from "./snippets";

/** A text to copy, in one click. */
function Copyable({ text, label }: { text: string; label: string }) {
  return (
    <div className="flex items-center gap-2 rounded-md border bg-inset py-1 pr-1 pl-3">
      <code className="min-w-0 flex-1 font-mono text-label wrap-anywhere">{text}</code>
      <CopyButton text={text} label={label} />
    </div>
  );
}

export function Connect() {
  const skill = agentSkill(window.location.origin);
  return (
    <Page title="Connect">
      <Card>
        <CardHeader title="Set up with an AI agent" qualifier="Codex, Claude Code, OpenCode and others">
          <a
            href="/gatekeeper/skill.md"
            target="_blank"
            rel="noreferrer"
            className="text-label text-accent hover:underline"
          >
            View the text
          </a>
        </CardHeader>
        <p className="mb-2.5 max-w-[72ch] text-muted">
          Your coding agent can set itself up. The skill file at this address tells it how, with your
          models; give it the sentence below. It asks before it changes a file.
        </p>
        <div className="flex flex-col gap-2">
          <Copyable text={skill.url} label="Copy agent skill URL" />
          <Copyable text={skill.sentence} label="Copy the sentence for your agent" />
        </div>
      </Card>
      <p className="max-w-[72ch] text-muted">
        Or set up a client by hand, and use it while the tunnel is connected. The key{" "}
        <code className="font-mono">gatekeeper</code> is a dummy value that is ignored: your SSH key,
        used by the tunnel, identifies you.
      </p>
      {snippets(window.location.origin).map(({ title, place, note, code }) => (
        <Card key={title}>
          <CardHeader title={title} qualifier={place}>
            <CopyButton text={code} label={`Copy ${title} settings`} />
          </CardHeader>
          <p className="mb-2.5 text-muted">{note}</p>
          <pre className="overflow-x-auto rounded-md border bg-inset px-3 py-2.5 font-mono text-label">
            {code}
          </pre>
        </Card>
      ))}
    </Page>
  );
}
