import { Popover as Primitive } from "radix-ui";
import type { ComponentProps } from "react";

import { cn } from "../cn";
import { menuPanel } from "./menu-style";

export const Popover = Primitive.Root;
export const PopoverTrigger = Primitive.Trigger;

/** A panel at its trigger for what is only read; commands belong in a `DropdownMenu`. */
export function PopoverContent({ className, ...props }: ComponentProps<typeof Primitive.Content>) {
  return (
    <Primitive.Portal>
      <Primitive.Content
        align="start"
        sideOffset={4}
        className={cn(
          menuPanel,
          "max-h-(--radix-popover-content-available-height) min-w-40 outline-none",
          className,
        )}
        {...props}
      />
    </Primitive.Portal>
  );
}
