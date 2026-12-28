// @vitest-environment jsdom
import type { Settings as Document, SettingsUpdate } from "@gatekeeper/shared/api";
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
import { Settings } from "../Settings";
import { Retention } from "./Retention";

afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.unstubAllGlobals();
});

const show = (node: ReactNode) =>
  render(<QueryClientProvider client={queryClient}>{node}</QueryClientProvider>);

const input = (label: string) => screen.getByLabelText<HTMLInputElement>(label);

/** The buttons of one card; both cards have a "Save". */
const card = (title: string) =>
  within(screen.getByRole("heading", { name: title }).closest("section")!);

test("each card sends only its own fields, and the other's unsaved input stays", async () => {
  const saved: SettingsUpdate[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "PUT") saved.push(JSON.parse(init.body as string));
    return respond(url.slice(API.length), init);
  });
  const elsewhere = (change: SettingsUpdate) =>
    respond("admin/settings", { method: "PUT", body: JSON.stringify(change) });
  const user = userEvent.setup();
  show(<Settings />);
  const type = async (label: string, value: string) => {
    await user.clear(input(label));
    await user.type(input(label), value);
  };
  const save = (title: string) => user.click(card(title).getByRole("button", { name: "Save" }));

  await screen.findByLabelText("New address");
  await type("Request records, days", "400");
  await type("New address", " new.example.com:22 ");
  await save("Public address");
  await waitFor(() => expect(saved).toHaveLength(1));
  await waitFor(() => expect(input("New address").value).toBe("new.example.com:22"));
  expect(input("Request records, days").value).toBe("400");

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
    { audit_retention_days: 365, usage_retention_days: 400 },
    { audit_retention_days: 500, usage_retention_days: 400 },
    { public_address: null },
  ]);
  expect(await elsewhere({}).json()).toMatchObject({
    public_address: null,
    audit_retention_days: 700,
    usage_retention_days: 400,
  });
});

test("while an address save is under way the field holds, and retention saves at once", async () => {
  const saved: SettingsUpdate[] = [];
  vi.stubGlobal("fetch", async (_: string, init: RequestInit) => {
    if (init.method === "PUT") {
      saved.push(JSON.parse(init.body as string));
      // The address save is never answered.
      if (saved.length === 1) await new Promise(() => {});
    }
    return Response.json(golden.settings);
  });
  const user = userEvent.setup();
  show(<Settings />);

  await user.type(await screen.findByLabelText("New address"), "0");
  await user.click(card("Public address").getByRole("button", { name: "Save" }));
  await waitFor(() => expect(saved).toHaveLength(1));
  // What the answer would replace cannot be typed.
  await user.type(input("New address"), "1");
  expect(input("New address").value).toBe("gate.example.com:22220");

  // A queued save would go out long after its check for periods changed meanwhile.
  await user.type(input("Request records, days"), "0");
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
      : Response.json(golden.settings),
  );
  const user = userEvent.setup();
  show(
    <>
      <Settings />
      <Toaster />
    </>,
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
