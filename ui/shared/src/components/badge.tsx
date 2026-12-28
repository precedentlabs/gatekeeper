import { cva, type VariantProps } from "class-variance-authority";
import type { ComponentProps } from "react";

import { cn } from "../cn";

const badge = cva(
  "inline-flex items-center gap-[5px] rounded-sm border text-micro whitespace-nowrap",
  {
    variants: {
      /** `pill` marks an attribute of a row, `tag` a state of a figure or object. */
      look: {
        pill: "px-2 py-px font-medium",
        tag: "border-transparent px-[7px] py-0.5 font-semibold",
      },
      tone: { neutral: "", accent: "", warning: "", danger: "", success: "" },
    },
    compoundVariants: [
      { look: "pill", tone: "neutral", class: "border-hairline-strong text-muted" },
      { look: "pill", tone: "accent", class: "border-accent/35 text-accent" },
      { look: "pill", tone: "warning", class: "border-warning/35 text-warning" },
      { look: "pill", tone: "danger", class: "border-danger/40 text-danger" },
      { look: "pill", tone: "success", class: "border-success/35 text-success" },
      { look: "tag", tone: "neutral", class: "bg-text/8 text-text" },
      { look: "tag", tone: "accent", class: "bg-accent/12 text-accent" },
      { look: "tag", tone: "warning", class: "bg-warning/12 text-warning" },
      { look: "tag", tone: "danger", class: "bg-danger/12 text-danger" },
      { look: "tag", tone: "success", class: "bg-success/12 text-success" },
    ],
    defaultVariants: { look: "pill", tone: "neutral" },
  },
);

type BadgeProps = ComponentProps<"span"> & VariantProps<typeof badge>;

export function Badge({ className, look, tone, ...props }: BadgeProps) {
  return <span className={cn(badge({ look, tone }), className)} {...props} />;
}
