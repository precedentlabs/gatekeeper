import { cleanup, configure } from "@testing-library/react";
import { afterEach, vi } from "vitest";

import { queryClient } from "./api/query";

// Its default of 1 s is too short on a loaded machine.
configure({ asyncUtilTimeout: 5_000 });

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});
