import { type ClassValue, clsx } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

/** Without the type scale of theme.css, `text-body` and `text-muted` would count as one property. */
const merge = extendTailwindMerge({
  extend: {
    theme: {
      text: ["micro", "label", "body", "title", "headline", "figure"],
      radius: ["swatch", "bar"],
    },
  },
});

/** Joins class names; a later Tailwind class replaces an earlier one for the same property. */
export function cn(...classes: ClassValue[]): string {
  return merge(clsx(classes));
}
