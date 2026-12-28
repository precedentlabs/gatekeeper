import { expect, test } from "vitest";

import { cn } from "./cn";

test.each([
  [["text-label text-muted"], "text-label text-muted"],
  [["text-body", "text-label"], "text-label"],
  [["text-muted", "text-danger"], "text-danger"],
  [["rounded-md", "rounded-bar"], "rounded-bar"],
])("%j merges to %s", (classes, merged) => {
  expect(cn(...classes)).toBe(merged);
});
