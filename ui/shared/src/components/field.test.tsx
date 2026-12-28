// @vitest-environment jsdom
import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";

import { Field } from "./field";
import { Input } from "./input";

test("an error is announced and becomes the description of the control", () => {
  const field = (error?: string) => (
    <Field label="Input price" help="USD per 1M tokens" error={error}>
      {(control) => <Input {...control} />}
    </Field>
  );
  const describedBy = () =>
    document.getElementById(
      screen.getByLabelText("Input price").getAttribute("aria-describedby") ?? "",
    )?.textContent;

  const { rerender } = render(field());
  expect(describedBy()).toBe("USD per 1M tokens");
  expect(screen.getByLabelText("Input price").getAttribute("aria-invalid")).toBe("false");
  expect(screen.queryByRole("alert")).toBeNull();

  rerender(field("Must not be negative"));
  expect(describedBy()).toBe("Must not be negative");
  expect(screen.getByLabelText("Input price").getAttribute("aria-invalid")).toBe("true");
  expect(screen.getByRole("alert").textContent).toBe("Must not be negative");
});
