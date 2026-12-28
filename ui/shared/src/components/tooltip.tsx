import { Tooltip as Primitive } from "radix-ui";
import type { ComponentProps } from "react";

import { cn } from "../cn";

/** Once, around the app. */
export const TooltipProvider = Primitive.Provider;
export const Tooltip = Primitive.Root;
export const TooltipTrigger = Primitive.Trigger;

export function TooltipContent({ className, ...props }: ComponentProps<typeof Primitive.Content>) {
  return (
    <Primitive.Portal>
      <Primitive.Content
        sideOffset={6}
        className={cn(
          "z-50 max-w-72 animate-fade-in rounded-lg border border-hairline-strong bg-overlay px-2.5 py-2 text-label",
          className,
        )}
        {...props}
      />
    </Primitive.Portal>
  );
}
