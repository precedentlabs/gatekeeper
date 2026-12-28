import { expect, test } from "vitest";

import { golden } from "./index";

test.each(Object.entries(golden))("%s.json is the typed fixture", async (name, body) => {
  await expect(`${JSON.stringify(body, null, 2)}\n`).toMatchFileSnapshot(`./${name}.json`);
});
