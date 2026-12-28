import type { ComponentProps } from "react";

import { cn } from "../cn";

export function Input({ className, ...props }: ComponentProps<"input">) {
  return (
    <input
      className={cn(
        "h-8 w-full min-w-0 rounded-md border bg-inset px-2.5 text-body transition-colors placeholder:text-muted disabled:opacity-45 aria-invalid:border-danger",
        className,
      )}
      {...props}
    />
  );
}
