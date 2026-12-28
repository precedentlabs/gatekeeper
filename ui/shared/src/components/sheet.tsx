import type { ComponentProps } from "react";

import { cn } from "../cn";
import { ModalPanel } from "./dialog";

export {
  Dialog as Sheet,
  DialogDescription as SheetDescription,
  DialogFooter as SheetFooter,
  DialogTitle as SheetTitle,
} from "./dialog";

/** A dialog docked to the right edge at full height. */
export function SheetContent({ className, ...props }: ComponentProps<typeof ModalPanel>) {
  return (
    <ModalPanel
      className={cn("inset-y-0 right-0 w-100 max-w-full animate-slide-in border-l", className)}
      {...props}
    />
  );
}
