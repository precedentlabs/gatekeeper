/** `/service/invoices`: what each tenant used of the service's models in one month, `YYYY-MM`. */
import type { InvoiceRow } from "@gatekeeper/shared/api";

import { API } from "./client";
import { useGet } from "./query";

export const useInvoices = (month: string) =>
  useGet<InvoiceRow[]>(`service/invoices?month=${month}`);

/** The month as a file, of the tenant at `slug` only if there is one. */
export function invoicesCsvUrl(month: string, slug?: string) {
  const params = new URLSearchParams({ month });
  if (slug !== undefined) params.set("tenant", slug);
  return `${API}service/invoices.csv?${params}`;
}
