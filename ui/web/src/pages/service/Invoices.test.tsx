// @vitest-environment jsdom
import type { InvoiceRow, Tenant, UsageBucket } from "@gatekeeper/shared/api";
import { golden } from "@gatekeeper/shared/fixtures";
import "@gatekeeper/shared/jsdom-stubs";
import { QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { cloneElement, type ReactElement, type ReactNode } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { API } from "../../api/client";
import { queryClient } from "../../api/query";
import { type Base, ScopeContext } from "../../api/scope";
import { type Range, useUsage } from "../../api/usage";
import { fillSeries } from "../../charts/series";
import { Usage } from "../admin/Usage";
import { Invoices } from "./Invoices";

// West of UTC, before the date formats are made: a month is never a time of the browser.
vi.hoisted(() => vi.stubEnv("TZ", "America/Los_Angeles"));

vi.mock("recharts", async (original) => ({
  ...(await original<typeof import("recharts")>()),
  // jsdom has no layout to measure.
  ResponsiveContainer: ({ children }: { children: ReactElement<{ width: number; height: number }> }) =>
    cloneElement(children, { width: 1000, height: 220 }),
}));

const [acme, globex] = golden.invoices as [InvoiceRow, InvoiceRow];

const rows: InvoiceRow[] = [
  acme,
  {
    ...acme,
    model: "gpt-5",
    requests: 6,
    estimated: 1,
    tok_in: 10,
    tok_cache_read: 20,
    tok_cache_write: 30,
    tok_out: 40,
    cost_nusd: 5_000_000,
  },
  globex,
  // Deleted, so not in the list of tenants.
  { ...globex, tenant_id: 9, tenant: "hooli", name: "Hooli", requests: 1, cost_nusd: 1 },
  // A deleted tenant whose slug and name a later one has.
  { ...globex, tenant_id: 8, requests: 2, cost_nusd: 3_000_000_000 },
];

// A day of a server in UTC, so not one that starts at the browser's midnight.
const bucket: UsageBucket = { ...golden.my_usage[0]!, ts: Date.UTC(2027, 0, 14), key: "acme" };

let asked: string[] = [];
let tenants: Tenant[];
let buckets: UsageBucket[];

beforeEach(() => {
  vi.stubEnv("TZ", "America/Los_Angeles");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(new Date(2027, 0, 15, 12));
  asked = [];
  tenants = golden.tenants;
  buckets = [bucket];
  vi.stubGlobal("fetch", async (url: string) => {
    const path = url.slice(API.length);
    asked.push(path);
    if (path === "service/tenants") return Response.json(tenants);
    if (path.startsWith("service/invoices?")) {
      return Response.json(path.endsWith("month=2026-12") ? rows : []);
    }
    return Response.json(buckets);
  });
});
afterEach(() => {
  cleanup();
  queryClient.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

const within = (base: Base) =>
  function Scope({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>
        <ScopeContext value={base}>{children}</ScopeContext>
      </QueryClientProvider>
    );
  };

function open(page = <Invoices />, base: Base = "service/") {
  render(page, { wrapper: within(base) });
  return userEvent.setup();
}

/** The cells of the table in the card titled `title`, row by row, without the header. */
const table = (title: string) => {
  const card = screen.getByRole("heading", { level: 2, name: title }).closest("section")!;
  return [...card.querySelectorAll("tbody tr")].map((row) =>
    [...row.children].map((cell) => cell.textContent),
  );
};

const choose = async (user: UserEvent, select: string, option: string) => {
  await user.click(screen.getByRole("combobox", { name: select }));
  await user.click(await screen.findByRole("option", { name: option }));
};

const csv = () => screen.getByRole("link", { name: "Download CSV" }).getAttribute("href");

test("last month is asked for as text and totalled per tenant before the models", async () => {
  open();
  await screen.findByRole("heading", { name: "Totals for December 2026" });

  expect(asked).toContain("service/invoices?month=2026-12");
  await screen.findByText("hooli · deleted");
  // Tenant with its slug, requests, of them estimated, cost: cents, which add up as they are shown.
  expect(table("Totals for December 2026")).toEqual([
    ["ACMEacme", "18,210", "13", "$103.15"],
    ["Globexglobex", "310", "0", "$2.22"],
    ["Globexglobex · deleted", "2", "0", "$3.00"],
    ["Hoolihooli · deleted", "1", "0", "$0.00"],
    ["Total", "18,523", "13", "$108.37"],
  ]);
  // Provider, model, requests, of them estimated, four token counts, cost: exact in the rows.
  expect(table("ACME")).toEqual([
    ["openai", "gpt-5-mini", "18,204", "12", "41,300,000", "12,100,000", "0", "5,000,412", "$103.14162"],
    ["openai", "gpt-5", "6", "1", "10", "20", "30", "40", "$0.005"],
    ["Total", "18,210", "13", "41,300,010", "12,100,020", "30", "5,000,452", "$103.15"],
  ]);
  expect(table("Hooli")[0]!.at(-1)).toBe("$0.000000001");
  expect(screen.queryByText(/may still grow/)).toBeNull();
  expect(screen.getByText(/^All amounts are in US dollars/).textContent).toContain(
    "In the CSV file, cost_nusd is in billionths of a US dollar: divide by 1,000,000,000.",
  );
});

test("the tenant and the month narrow the page and the CSV file alike", async () => {
  const user = open();
  await screen.findByRole("heading", { name: "Totals for December 2026" });
  expect(csv()).toBe(`${API}service/invoices.csv?month=2026-12`);

  // The server's filter is the slug, so a reused one brings both tenants.
  await choose(user, "Tenant", "Globex");
  expect(csv()).toBe(`${API}service/invoices.csv?month=2026-12&tenant=globex`);
  expect(table("Totals for December 2026").map(([name]) => name)).toEqual([
    "Globexglobex",
    "Globexglobex · deleted",
    "Total",
  ]);
  expect(screen.getByText("globex · December 2026")).toBeTruthy();
  expect(screen.getByText("globex · deleted · December 2026")).toBeTruthy();
  expect(screen.queryByRole("heading", { name: "ACME" })).toBeNull();

  await choose(user, "Tenant", "Hooli");
  expect(table("Totals for December 2026")).toEqual([
    ["Hoolihooli · deleted", "1", "0", "$0.00"],
  ]);

  // A month without rows of the deleted tenant keeps it chosen.
  await choose(user, "Month", "January 2027");
  await screen.findByText("No usage of the service’s models by Hooli in January 2027.");
  expect(asked).toContain("service/invoices?month=2027-01");
  expect(screen.getByRole("combobox", { name: "Tenant" }).textContent).toBe("Hooli");
  expect(csv()).toBe(`${API}service/invoices.csv?month=2027-01&tenant=hooli`);
  expect(screen.getByText(/^January 2027 may not be over yet, so these amounts may still grow/)).toBeTruthy();

  await choose(user, "Tenant", "All tenants");
  expect(csv()).toBe(`${API}service/invoices.csv?month=2027-01`);
});

test.each([
  ["Australia/Sydney", "2026-12-31T22:00Z", "November 2026", "December 2026"],
  // Over in UTC, but not yet in the last zone.
  ["Europe/Berlin", "2027-01-01T11:59Z", "November 2026", "December 2026"],
  ["America/Los_Angeles", "2027-01-01T12:00Z", "December 2026", "January 2027"],
])("a month is complete once it is over in every zone: %s, %s", async (zone, now, last, running) => {
  vi.stubEnv("TZ", zone);
  vi.setSystemTime(new Date(now));
  const user = open();
  expect(screen.getByRole("combobox", { name: "Month" }).textContent).toBe(last);
  expect(screen.queryByText(/may still grow/)).toBeNull();
  await choose(user, "Month", running);
  expect(screen.getByText(/may still grow/).textContent).toContain(running);
});

test("the usage over time calls tenants what the choice of the tenant calls them", async () => {
  tenants = [...golden.tenants, { ...golden.tenants[1]!, id: 7, slug: "globex-us" }];
  const keys = ["acme", "globex", "globex-us", "globex (deleted)"];
  buckets = keys.map((key) => ({ ...bucket, key }));
  const user = open();
  await screen.findByRole("button", { name: "ACME" });
  const shown = () => table("By tenant").map(([name]) => name);
  expect(shown()).toEqual(["ACME", "Globex (globex)", "Globex (globex-us)", "globex (deleted)"]);
  await user.click(screen.getByRole("button", { name: "ACME" }));
  expect(screen.getByRole("button", { name: "Show all" }).parentElement!.textContent).toContain(
    "Tenant ACME",
  );
  await choose(user, "Tenant", "Globex (globex-us)");
  expect(csv()).toContain("&tenant=globex-us");

  // A provider may be called like a tenant's slug.
  await choose(user, "Group by", "By provider");
  await screen.findByRole("heading", { name: "By provider" });
  expect(table("By provider").map(([name]) => name)).toEqual(keys);
});

const january: Range = { from: "2027-01-01", to: "2027-01-31" };
const oneDay: Range = { from: "2027-01-31", to: "2027-01-31" };

test.each<[string, number, Range, string, string, number]>([
  ["Europe/Berlin", 0, january, "2027-01-01", "2027-01-31", 31],
  ["Pacific/Auckland", 0, january, "2027-01-01", "2027-01-31", 31],
  ["America/Los_Angeles", 13, january, "2027-01-01", "2027-01-31", 31],
  ["Europe/Berlin", -10, january, "2027-01-01", "2027-01-31", 31],
  ["Europe/Berlin", 0, oneDay, "2027-01-31", "2027-01-31", 1],
  ["Europe/Berlin", 0, "7d", "2027-01-28", "2027-02-03", 7],
  // The server's today is the browser's yesterday, and its tomorrow.
  ["Pacific/Auckland", 0, "7d", "2027-01-28", "2027-02-03", 7],
  ["America/Los_Angeles", 13, "30d", "2027-01-06", "2027-02-04", 30],
])("in %s, of a server at UTC%i, %j is its days only", async (zone, offset, range, first, last, n) => {
  vi.stubEnv("TZ", zone);
  vi.setSystemTime(new Date("2027-02-03T22:00Z"));
  const DAY = 86_400_000;
  const ahead = offset * 3_600_000;
  // Every day that the query touches, as the server cuts them.
  const days: number[] = [];
  vi.stubGlobal("fetch", async (url: string) => {
    const query = new URL(url, "http://localhost").searchParams;
    const from = Number(query.get("from")) + ahead;
    for (let day = from - (from % DAY); day < Number(query.get("to")) + ahead; day += DAY) {
      days.push(day - ahead);
    }
    // Only days with usage are sent.
    return Response.json([{ ...bucket, ts: days[days.length >> 1] }]);
  });
  const { result } = renderHook(() => useUsage(range, "tenant", true), { wrapper: within("service/") });
  await waitFor(() => expect(result.current.data).toBeDefined());

  const dates = days.map((ts) => new Date(ts + ahead).toISOString().slice(0, 10));
  expect([dates[0], dates.at(-1), dates.length]).toEqual([first, last, n]);
  expect(fillSeries(result.current.data!).map(({ ts }) => ts)).toEqual(days);
});

test.each([
  ["the service's", <Invoices />, "service/", "tenant", false],
  ["a tenant's", <Usage />, "admin/", "user", true],
] as const)("%s usage page, case %#", async (_, page, base, group, hours) => {
  const user = open(page, base);
  await screen.findByRole("columnheader", { name: "Cost" });

  expect(asked.some((path) => path.startsWith(`${base}usage?`) && path.endsWith(`=${group}`))).toBe(
    true,
  );
  expect(screen.queryByRole("columnheader", { name: "Average wait" }) !== null).toBe(hours);
  // The ledger's days are whole, so only a tenant's first and last bar may be cut off.
  const note = screen.getByText(/server's time zone/);
  expect(note.textContent.includes("part of a day")).toBe(hours);
  await user.click(screen.getByRole("combobox", { name: "Range" }));
  expect(screen.queryByRole("option", { name: "Last 24 hours" }) !== null).toBe(hours);

  // Two days or less are cut into hours, which the service's ledger does not have.
  await user.click(screen.getByRole("option", { name: "Custom range" }));
  fireEvent.change(screen.getByLabelText("From"), { target: { value: "2027-01-15" } });
  // The ledger is asked for a moment within the day, a tenant's log for the browser's whole day.
  const day = new URLSearchParams({
    from: String(hours ? new Date(2027, 0, 15).getTime() : Date.UTC(2027, 0, 15, 10)),
    to: String(hours ? new Date(2027, 0, 16).getTime() : Date.UTC(2027, 0, 15, 10) + 1),
    bucket: hours ? "hour" : "day",
    group_by: group,
  });
  await waitFor(() => expect(asked).toContain(`${base}usage?${day}`));
});
