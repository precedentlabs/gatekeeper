import { Toaster as Sonner } from "sonner";

export { toast } from "sonner";

/** Once, at the root of the app. */
export function Toaster() {
  return (
    <Sonner
      // Collapsed stacking needs the default styles, which `unstyled` turns off.
      expand
      position="bottom-right"
      toastOptions={{
        unstyled: true,
        classNames: {
          toast:
            "flex w-(--width) items-start gap-2.5 rounded-lg border border-hairline-strong bg-overlay px-3.5 py-3 text-body text-text [&_svg]:size-4",
          title: "font-medium",
          description: "text-label text-muted",
          success: "[&_[data-icon]]:text-success",
          warning: "[&_[data-icon]]:text-warning",
          error: "border-danger/50 [&_[data-icon]]:text-danger",
        },
      }}
    />
  );
}
