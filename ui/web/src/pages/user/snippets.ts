/** The client settings of docs/design.md step 8 for the tunnel at `origin`, such as this page's. */
export function snippets(origin: string) {
  return [
    {
      title: "Codex",
      place: "~/.codex/config.toml",
      note: "In a file that already has settings, put the model_provider line above the first [table] and the rest at the end.",
      code: `model_provider = "gatekeeper"

[model_providers.gatekeeper]
name = "GateKeeper"
base_url = "${origin}/v1"
wire_api = "responses"`,
    },
    {
      title: "Claude Code",
      place: "environment",
      code: `export ANTHROPIC_BASE_URL=${origin}
export ANTHROPIC_AUTH_TOKEN=gatekeeper
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1`,
    },
    {
      title: "OpenAI SDK",
      place: "environment",
      code: `export OPENAI_BASE_URL=${origin}/v1
export OPENAI_API_KEY=gatekeeper`,
    },
  ];
}
