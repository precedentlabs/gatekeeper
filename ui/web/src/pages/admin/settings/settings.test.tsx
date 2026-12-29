// @vitest-environment jsdom
import type { ServiceSettingsUpdate, Settings as Document, SettingsUpdate } from "@gatekeeper/shared/api";
import { Toaster } from "@gatekeeper/shared/components/toast";
import { golden } from "@gatekeeper/shared/fixtures";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";

import { API } from "../../../api/client";
import { respond } from "../../../api/fixtures";
import { queryClient } from "../../../api/query";
import { type Base, ScopeContext } from "../../../api/scope";
import { Settings } from "../Settings";
import { Retention } from "./Retention";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const show = (node: ReactNode, base: Base = "admin/") =>
  render(
    <QueryClientProvider client={queryClient}>
      <ScopeContext value={base}>{node}</ScopeContext>
    </QueryClientProvider>,
  );

const input = (label: string) => screen.getByLabelText<HTMLInputElement>(label);

/** The buttons of one card; both cards have a "Save". */
const card = (title: string) =>
  within(screen.getByRole("heading", { name: title }).closest("section")!);

test("each card sends only its own fields, and the other's unsaved input stays", async () => {
  const saved: ServiceSettingsUpdate[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") saved.push(JSON.parse(init.body as string));
    return respond(url.slice(API.length), init);
  });
  const elsewhere = (change: ServiceSettingsUpdate) =>
    respond("service/settings", { method: "PUT", body: JSON.stringify(change) });
  const user = userEvent.setup();
  show(<Settings />, "service/");
  const type = async (label: string, value: string) => {
    await user.clear(input(label));
    await user.type(input(label), value);
  };
  const save = (title: string) => user.click(card(title).getByRole("button", { name: "Save" }));

  await screen.findByLabelText("New address");
  await type("Audit log, days", "400");
  await type("New address", " new.example.com:22 ");
  await save("Public address");
  await waitFor(() => expect(saved).toHaveLength(1));
  await waitFor(() => expect(input("New address").value).toBe("new.example.com:22"));
  expect(input("Audit log, days").value).toBe("400");

  await type("New address", "typed.example.com:1");
  await save("Retention");
  await waitFor(() => expect(saved).toHaveLength(2));
  expect(input("New address").value).toBe("typed.example.com:1");

  // Another admin changes the address while this page is open.
  elsewhere({ public_address: "other.example.com:2222" });
  await type("Audit log, days", "500");
  await save("Retention");
  await waitFor(() => expect(input("New address").value).toBe("other.example.com:2222"));

  // Another admin lengthens a period, then this one goes back to the config file's address.
  elsewhere({ audit_retention_days: 700 });
  const reset = () => screen.getByRole<HTMLButtonElement>("button", { name: /config file's value/ });
  await user.click(reset());
  await waitFor(() => expect(input("New address").value).toBe("10.20.0.5:2222"));
  expect(reset().disabled).toBe(true);
  expect(card("Public address").getByText("From the config file")).toBeDefined();

  expect(saved).toEqual([
    { public_address: "new.example.com:22" },
    { audit_retention_days: 400 },
    { audit_retention_days: 500 },
    { public_address: null },
  ]);
  expect(await elsewhere({}).json()).toMatchObject({
    public_address: null,
    audit_retention_days: 700,
  });
});

test("while an address save is under way the field holds, and retention saves at once", async () => {
  const saved: ServiceSettingsUpdate[] = [];
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      // The address save is never answered.
      if (saved.length === 1) await new Promise(() => {});
    }
    return Response.json(golden.service_settings);
  });
  const user = userEvent.setup();
  show(<Settings />, "service/");

  await user.type(await screen.findByLabelText("New address"), "0");
  await user.click(card("Public address").getByRole("button", { name: "Save" }));
  await waitFor(() => expect(saved).toHaveLength(1));
  // What the answer would replace cannot be typed.
  await user.type(input("New address"), "1");
  expect(input("New address").value).toBe("gate.example.com:22220");

  // A queued save would go out long after its check for periods changed meanwhile.
  await user.type(input("Audit log, days"), "0");
  await user.click(card("Retention").getByRole("button", { name: "Save" }));
  await waitFor(() => expect(saved).toHaveLength(2));
});

test.each([
  [400, "shows at the field"],
  [500, "is not blamed on the field"],
])("a save refused with %i %s and keeps what was typed", async (status) => {
  const message = `refused with ${status}`;
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) =>
    init.method === "PUT"
      ? Response.json({ error: { message } }, { status })
      : Response.json(golden.service_settings),
  );
  const user = userEvent.setup();
  show(
    <>
      <Settings />
      <Toaster />
    </>,
    "service/",
  );
  const address = await screen.findByLabelText<HTMLInputElement>("New address");

  await user.type(address, "x");
  await user.click(card("Public address").getByRole("button", { name: "Save" }));
  await screen.findByText(message);
  expect(address.value).toBe("gate.example.com:2222x");
  expect(address.getAttribute("aria-invalid")).toBe(String(status === 400));
  expect(screen.queryByRole("alert") !== null).toBe(status === 400);

  // The refusal was about what was typed before.
  await user.type(address, "y");
  expect(address.getAttribute("aria-invalid")).toBe("false");
});

test("a shorter period is confirmed with the server's count, a longer one is saved at once", async () => {
  let stored: Document = golden.settings;
  const saved: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      stored = { ...stored, ...(saved.at(-1) as SettingsUpdate) };
    } else if (url.includes("?")) {
      expect(url).toContain("audit_retention_days=30&usage_retention_days=365");
      return Response.json({ ...stored, audit_retention_days: 30, audit_next_purge: 9_321 });
    }
    return Response.json(stored);
  });
  const user = userEvent.setup();
  show(<Retention />);
  const audit = () => input("Audit log, days");
  const save = () => screen.getByRole<HTMLButtonElement>("button", { name: "Save" });
  const type = async (days: string) => {
    await user.clear(audit());
    await user.type(audit(), days);
  };
  const periods = (audit_retention_days: number) => ({
    audit_retention_days,
    usage_retention_days: 365,
  });

  await screen.findByLabelText("Audit log, days");
  expect(save().disabled).toBe(true);
  await type("29");
  expect(save().disabled).toBe(true);

  await type("30");
  await user.click(save());
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.textContent).toContain("9,321 audit entries");
  expect(dialog.textContent).not.toContain("request records");
  expect(saved).toEqual([]);
  await user.click(screen.getByRole("button", { name: "Shorten retention" }));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
  expect(saved).toEqual([periods(30)]);

  await waitFor(() => expect(audit().value).toBe("30"));
  await type("400");
  await user.click(save());
  await waitFor(() => expect(saved).toHaveLength(2));
  expect(saved[1]).toEqual(periods(400));
  expect(screen.queryByRole("alertdialog")).toBeNull();

  // Another admin lengthens a period while this page is open: it is not shortened unasked.
  await waitFor(() => expect(save().disabled).toBe(true));
  stored = { ...stored, audit_retention_days: 3650 };
  await type("500");
  await user.click(save());
  await waitFor(() => expect(audit().value).toBe("3650"));

  // The same while the dialog is open.
  await type("30");
  await user.click(save());
  await screen.findByRole("alertdialog");
  stored = { ...stored, usage_retention_days: 3650 };
  await user.click(screen.getByRole("button", { name: "Shorten retention" }));
  await waitFor(() => expect(input("Request records, days").value).toBe("3650"));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  expect(saved).toHaveLength(2);
});

test("a warning level from 1 to 99 is saved and nothing else with it", async () => {
  let stored: Document = golden.settings;
  const saved: unknown[] = [];
  let answer = () => {};
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      await new Promise<void>((resolve) => (answer = resolve));
      stored = { ...stored, ...(saved.at(-1) as SettingsUpdate) };
    }
    return Response.json(stored);
  });
  const user = userEvent.setup();
  show(<Settings />);
  const level = () => input("Warning level, percent");
  const save = () => card("Warning level").getByRole<HTMLButtonElement>("button", { name: "Save" });
  const type = async (label: string, value: string) => {
    await user.clear(input(label));
    if (value) await user.type(input(label), value);
  };

  await screen.findByLabelText("Warning level, percent");
  expect(level().value).toBe("80");
  expect(save().disabled).toBe(true);
  for (const wrong of ["", "0", "100", "1.5"]) {
    await type("Warning level, percent", wrong);
    expect(save().disabled, wrong).toBe(true);
    expect(level().getAttribute("aria-invalid"), wrong).toBe("true");
  }
  for (const right of ["1", "99"]) {
    await type("Warning level, percent", right);
    expect(save().disabled, right).toBe(false);
  }

  await type("Audit log, days", "400");
  await user.click(save());
  await waitFor(() => expect(saved).toEqual([{ warn_percent: 99 }]));
  // What is typed now would be lost with the reset that follows the answer.
  expect(level().readOnly).toBe(true);
  answer();
  await waitFor(() => expect(level().readOnly).toBe(false));
  expect(save().disabled).toBe(true);
  expect(level().value).toBe("99");
  // The other card keeps what was typed there.
  expect(input("Audit log, days").value).toBe("400");
});

test("a service admin's shorter audit period is previewed with that period alone", async () => {
  const saved: ServiceSettingsUpdate[] = [];
  const queries: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      return Response.json(golden.service_settings);
    }
    if (!url.includes("?")) return Response.json(golden.service_settings);
    queries.push(url);
    return Response.json({ ...golden.service_settings, audit_retention_days: 30 });
  });
  const user = userEvent.setup();
  show(<Settings />, "service/");

  const audit = await screen.findByLabelText("Audit log, days");
  await user.clear(audit);
  await user.type(audit, "30");
  await user.click(card("Retention").getByRole("button", { name: "Save" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(dialog.textContent).toContain("37 audit entries");
  expect(queries.filter((url) => url.includes("?"))).toEqual([
    `${API}service/settings?audit_retention_days=30`,
  ]);
  await user.click(screen.getByRole("button", { name: "Shorten retention" }));
  await waitFor(() => expect(saved).toHaveLength(1));
  expect(saved).toEqual([{ audit_retention_days: 30 }]);
});

test("an organization has both periods and no public address, the service only its own", async () => {
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) =>
    respond(url.slice(API.length), init),
  );
  for (const [base, labels] of [
    ["admin/", ["Audit log, days", "Request records, days", "Warning level, percent"]],
    ["service/", ["New address", "Audit log, days"]],
  ] as const) {
    show(<Settings />, base);
    await screen.findByLabelText("Audit log, days");
    const fields = [...document.querySelectorAll("label")].map((label) => label.textContent);
    expect(fields).toEqual(labels);
    const told = screen.queryByText(/^Service admins have full access to this organization\./);
    expect(told !== null, base).toBe(base === "admin/");
    cleanup();
  }
});
