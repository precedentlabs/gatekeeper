import { Tabs as Primitive } from "radix-ui";
import type { ComponentProps } from "react";

import { cn } from "../cn";

export const Tabs = Primitive.Root;
export const TabsContent = Primitive.Content;

export function TabsList({ className, ...props }: ComponentProps<typeof Primitive.List>) {
  return <Primitive.List className={cn("flex gap-5 border-b", className)} {...props} />;
}

export function TabsTrigger({ className, ...props }: ComponentProps<typeof Primitive.Trigger>) {
  return (
    <Primitive.Trigger
      className={cn(
        "-mb-px cursor-pointer border-b-2 border-transparent pb-2 text-body font-medium text-muted transition-colors enabled:hover:text-text disabled:cursor-default disabled:opacity-45 data-[state=active]:border-accent data-[state=active]:text-text",
        className,
      )}
      {...props}
    />
  );
}
