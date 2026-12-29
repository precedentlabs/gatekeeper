// The server reads the same files for the skill file (docs/design.md steps 8 and 13).
import claudeCode from "@gatekeeper/shared/snippets/claude-code.json?raw";
import codex from "@gatekeeper/shared/snippets/codex.toml?raw";
import openai from "@gatekeeper/shared/snippets/openai.sh?raw";

/** The skill file for coding agents and what to tell one, for the tunnel at `origin`. */
export function agentSkill(origin: string) {
  const url = `${origin}/gatekeeper/skill.md`;
  return { url, sentence: `Read ${url} and set up GateKeeper in this tool.` };
}

/** The client settings of docs/design.md step 8 for the tunnel at `origin`, such as this page's. */
export function snippets(origin: string) {
  const at = (snippet: string) => snippet.trimEnd().replaceAll("{origin}", origin);
  return [
    {
      title: "Codex",
      place: "~/.codex/config.toml",
      note: 'In a file that already has settings, put the lines before [model_providers.gatekeeper] above the first [table] and the rest at the end. Choose one of your models with a line model = "name" next to them.',
      code: at(codex),
    },
    {
      title: "Claude Code",
      place: "~/.claude/settings.json",
      note: 'Merge into the file; in Windows it is %USERPROFILE%\\.claude\\settings.json. If your models are not the ones Claude Code asks for, add "model": "name" with one of yours.',
      code: at(claudeCode),
    },
    {
      title: "OpenAI SDK",
      place: "environment",
      note: 'In PowerShell, write $env:NAME = "value" instead of export NAME=value.',
      code: at(openai),
    },
  ];
}
