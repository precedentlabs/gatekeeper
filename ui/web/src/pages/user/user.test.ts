import type { PathLimits } from "@gatekeeper/shared/api";
import { expect, test } from "vitest";

import { windowText } from "./limits";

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
