import type { PathLimits } from "@gatekeeper/shared/api";
import { expect, test } from "vitest";

import { limitView, windowText } from "./limits";
import { snippets } from "./snippets";

test("every snippet points at the address the page was opened on", () => {
  const [codex, claude, openai] = snippets("http://127.0.0.1:9191").map((s) => s.code);
  expect(codex).toContain('base_url = "http://127.0.0.1:9191/v1"');
  expect(claude).toContain("ANTHROPIC_BASE_URL=http://127.0.0.1:9191\n");
  expect(openai).toContain("OPENAI_BASE_URL=http://127.0.0.1:9191/v1\n");
});

test.each([
  ["unlimited", null, "Unlimited", null, "neutral"],
  ["limited", { limit: 60, used: 12 }, "12 of 60", 0.2, "neutral"],
  ["nearly used up", { limit: 10, used: 8 }, "8 of 10", 0.8, "warning"],
  ["exhausted", { limit: 4, used: 4 }, "4 of 4", 1, "danger"],
  ["over a lowered limit", { limit: 4, used: 6 }, "6 of 4", 1, "danger"],
])("%s limit", (_, use, text, filled, tone) => {
  expect(limitView(use)).toEqual({ text, filled, tone });
});

test("a closed window says when it opens next, if it does", () => {
  const path: PathLimits = {
    policy: "p",
    rpm: null,
    concurrency: null,
    open_now: false,
    opens_at: null,
    qos: "low",
  };
  const opens_at = new Date(2026, 11, 29, 7, 0).getTime();
  expect(windowText({ ...path, open_now: true })).toBe("Open");
  expect(windowText({ ...path, opens_at })).toBe("Closed, opens Dec 29, 2026, 07:00");
  expect(windowText(path)).toBe("Closed");
});
