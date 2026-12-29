import type { ComponentProps } from "react";

import { cn } from "../cn";

/** Right-aligned column, for every number. Set it on the head and the cells. */
type Numeric = { numeric?: boolean };

export function Table({ className, ...props }: ComponentProps<"table">) {
  return (
    // `relative`: otherwise a heading only for screen readers would widen the page, not this box.
    <div className="relative overflow-x-auto">
      <table className={cn("w-full border-collapse text-body", className)} {...props} />
    </div>
  );
}

export const TableHeader = (props: ComponentProps<"thead">) => <thead {...props} />;

export function TableBody({ className, ...props }: ComponentProps<"tbody">) {
  return (
    <tbody
      className={cn("[&>tr]:border-hairline-faint [&>tr]:last:border-b-0 [&>tr]:hover:bg-text/2", className)}
      {...props}
    />
  );
}

export function TableRow({ className, ...props }: ComponentProps<"tr">) {
  return <tr className={cn("border-b", className)} {...props} />;
}

export function TableHead({ className, numeric, ...props }: ComponentProps<"th"> & Numeric) {
  return (
    <th
      scope="col"
      className={cn(
        "px-3 pb-2.5 max-xl:px-2 text-left text-label font-medium whitespace-nowrap text-muted first:pl-5 last:pr-5",
        numeric && "text-right",
        className,
      )}
      {...props}
    />
  );
}

export function TableCell({ className, numeric, ...props }: ComponentProps<"td"> & Numeric) {
  return (
    <td
      className={cn(
        "px-3 py-2.5 max-xl:px-2 whitespace-nowrap first:pl-5 last:pr-5",
        numeric && "text-right",
        className,
      )}
      {...props}
    />
  );
}
