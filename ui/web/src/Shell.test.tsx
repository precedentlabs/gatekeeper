import { golden } from "@gatekeeper/shared/fixtures";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { expect, test } from "vitest";

import { Sidebar } from "./Shell";

test.each([
  ["admin key", golden.me, true],
  ["everyday key", { ...golden.me, is_admin_key: false }, false],
  ["not answered yet", undefined, false],
])("%s: the user pages always show, the admin section only for an admin key", (_, me, admin) => {
  const html = renderToStaticMarkup(
    <MemoryRouter>
      <Sidebar me={me} />
    </MemoryRouter>,
  );
  expect(html).toContain('aria-label="Your account"');
  expect(html.includes('aria-label="Admin"')).toBe(admin);
  expect(html.includes('href="/admin/users"')).toBe(admin);
});
