// @vitest-environment jsdom
import type { AssignedProvider } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";

import { AssignedCard } from "./AssignedCard";

afterEach(cleanup);

const [openai, , mistral] = golden.assigned_providers as AssignedProvider[];

function show(provider: AssignedProvider) {
  render(<AssignedCard provider={provider} />);
  return within(screen.getByRole("region", { name: `${provider.name}, provided by your service` }));
}

const rowOf = (model: string) => screen.getByText(model).closest("tr")!.textContent;

test("a global provider's card shows its models, health and use, and nothing to change them", () => {
  const card = show(openai!);
  card.getByText("healthy");
  const limits = card.getAllByRole("listitem").map((item) => item.textContent);
  expect(limits).toEqual([
    "Requests in the last minute12 of 600",
    "Running now2 of 20",
    "Monthly budget$103.14 of $2000",
    "Monthly output token limit5,000,412 of 5,000,000 tokensused up",
  ]);
  expect(rowOf("gpt-5-mini")).toBe(
    "gpt-5-miniGPT-5 minichat, completions, responses$1.25$0.125$0$10",
  );
  expect(rowOf("qwen3-coder")).toContain("hidden by your own model");
  expect(card.queryByText("No longer assigned")).toBeNull();
  for (const role of ["button", "link", "textbox", "switch", "checkbox", "combobox"]) {
    expect(card.queryAllByRole(role), role).toEqual([]);
  }
});

test("a withdrawn provider's card says so once, without health or limits", () => {
  const card = show(mistral!);
  card.getByText("No longer assigned");
  expect(card.queryByText("unhealthy")).toBeNull();
  expect(card.queryByRole("list")).toBeNull();
  expect(rowOf("mistral-large")).toBe("mistral-largeMistral Largenone$2$0.2$0$6");
});

test("a model withdrawn from an assigned provider says so at the model", () => {
  const [first, ...others] = openai!.models;
  show({ ...openai!, models: [{ ...first!, assigned: false, apis: [] }, ...others] });
  expect(rowOf("gpt-5-mini")).toContain("No longer assigned");
  expect(rowOf("qwen3-coder")).not.toContain("No longer assigned");
});

test.each<[string, (models: AssignedProvider["models"]) => AssignedProvider["models"]]>([
  // What `Provider::new` in api/assigned.rs calls unhealthy without any model.
  ["without a model", () => []],
  ["with withdrawn models only", (all) => all.map((model) => ({ ...model, assigned: false }))],
])("an assigned provider %s is not called unhealthy", (name, offered) => {
  const card = show({ ...openai!, health: "unhealthy", models: offered(openai!.models) });
  card.getByText("no models");
  expect(card.queryByText("unhealthy"), name).toBeNull();
});
