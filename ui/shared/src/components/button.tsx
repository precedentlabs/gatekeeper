import { cva, type VariantProps } from "class-variance-authority";
import { Slot } from "radix-ui";
import type { ComponentProps } from "react";

import { cn } from "../cn";

const button = cva(
  "inline-flex shrink-0 cursor-pointer items-center justify-center gap-[7px] rounded-md border font-medium whitespace-nowrap transition-colors disabled:cursor-default disabled:opacity-45 [&_svg]:size-3.5",
  {
    variants: {
      variant: {
        default:
          "bg-surface enabled:hover:border-hairline-strong enabled:hover:bg-surface-raised [a&]:hover:border-hairline-strong [a&]:hover:bg-surface-raised",
        /** At most one per card. */
        primary:
          "border-accent bg-accent text-accent-ink enabled:hover:border-accent-hover enabled:hover:bg-accent-hover enabled:active:bg-accent-pressed [a&]:hover:border-accent-hover [a&]:hover:bg-accent-hover [a&]:active:bg-accent-pressed",
        ghost:
          "border-transparent text-muted enabled:hover:border-hairline enabled:hover:bg-surface-raised enabled:hover:text-text [a&]:hover:border-hairline [a&]:hover:bg-surface-raised [a&]:hover:text-text",
        /** Destructive actions; always confirm. */
        danger:
          "bg-surface text-danger enabled:hover:border-danger/50 enabled:hover:bg-danger/8 [a&]:hover:border-danger/50 [a&]:hover:bg-danger/8",
      },
      size: {
        default: "h-8 px-3 text-body",
        small: "h-7 px-2.5 text-label",
        /** Needs an `aria-label`. */
        icon: "size-7",
      },
    },
    defaultVariants: { variant: "default", size: "default" },
  },
);

type ButtonProps = ComponentProps<"button"> & VariantProps<typeof button> & { asChild?: boolean };

export function Button({ className, variant, size, asChild, type, ...props }: ButtonProps) {
  const Component = asChild ? Slot.Root : "button";
  return (
    <Component
      type={asChild ? type : (type ?? "button")}
      className={cn(button({ variant, size }), className)}
      {...props}
    />
  );
}
