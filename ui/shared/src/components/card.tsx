import type { ComponentProps, ReactNode } from "react";

import { cn } from "../cn";

/** `flush` lets a table run to the card's edges. */
export function Card({ className, flush, ...props }: ComponentProps<"section"> & { flush?: boolean }) {
  return (
    <section
      className={cn(
        "min-w-0 rounded-xl border bg-surface",
        flush ? "pt-4.5 pb-1.5 *:data-[slot=card-header]:px-5" : "px-5 py-4.5 max-sm:p-4",
        className,
      )}
      {...props}
    />
  );
}

type CardHeaderProps = {
  title: string;
  /** Muted range or unit after the title, such as "last 24 hours". */
  qualifier?: ReactNode;
  /** One action group at the right. */
  children?: ReactNode;
};

export function CardHeader({ title, qualifier, children }: CardHeaderProps) {
  return (
    <header data-slot="card-header" className="mb-3.5 flex min-h-7 flex-wrap items-center gap-2">
      <h2 className="min-w-0 text-title font-semibold wrap-anywhere">{title}</h2>
      {qualifier !== undefined && <span className="text-label text-muted">{qualifier}</span>}
      <div className="ml-auto flex items-center gap-2">{children}</div>
    </header>
  );
}
