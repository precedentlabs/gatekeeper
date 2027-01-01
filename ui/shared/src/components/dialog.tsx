import { X } from "lucide-react";
import { Dialog as Primitive } from "radix-ui";
import { type ComponentProps, createContext, useContext, useState } from "react";

import { cn } from "../cn";
import { Button } from "./button";

/*
 * Radix returns the focus to a `Dialog.Trigger`. These dialogs open from state and have none, so
 * each remembers what had the focus and, for when that element is deleted, the focusable element
 * around it, such as a row, and the page's `<main>`. One opened from another dialog also keeps that
 * panel, and that dialog's own way back, for when it has handed over.
 */

/** Where the focus may return to, the nearest first. */
const ReturnPath = createContext<HTMLElement[]>([]);
const panelPaths = new WeakMap<Element, HTMLElement[]>();

function pathFromFocus(): HTMLElement[] {
  let focused = document.activeElement;
  // A menu's items are gone once it has closed; its trigger, which labels it, stays.
  const menu = focused?.closest("[role=menu]");
  if (menu) focused = document.getElementById(menu.getAttribute("aria-labelledby")!);
  if (!(focused instanceof HTMLElement)) return [];
  const around = focused.parentElement?.closest<HTMLElement>("[tabindex]");
  const near = [focused, around, focused.closest("main")].filter((element) => element != null);
  const panel = focused.closest<HTMLElement>("[role=dialog], [role=alertdialog]");
  return panel ? [...near, panel, ...(panelPaths.get(panel) ?? [])] : near;
}

const releaseFocus = ({ currentTarget }: Event) =>
  (currentTarget as HTMLElement).removeAttribute("tabindex");

export function Dialog(props: ComponentProps<typeof Primitive.Root>) {
  // Read while rendering: `autoFocus` and a dialog closing in the same commit move the focus.
  const [seen, setSeen] = useState<{ open?: boolean; path: HTMLElement[] }>({ path: [] });
  if (props.open !== seen.open) {
    setSeen({ open: props.open, path: props.open ? pathFromFocus() : seen.path });
  }
  return (
    <ReturnPath value={seen.path}>
      <Primitive.Root {...props} />
    </ReturnPath>
  );
}

/** The modal panel without a position; `DialogContent` and `SheetContent` place it. */
export function ModalPanel({
  className,
  children,
  dismissible = true,
  onEscapeKeyDown,
  onInteractOutside,
  ...props
}: ComponentProps<typeof Primitive.Content> & { dismissible?: boolean }) {
  const path = useContext(ReturnPath);
  return (
    <Primitive.Portal>
      <Primitive.Overlay className="fixed inset-0 z-50 animate-fade-in bg-scrim" />
      <Primitive.Content
        className={cn(
          "fixed z-50 flex flex-col gap-4 overflow-y-auto border-hairline-strong bg-surface p-5 outline-none",
          className,
        )}
        ref={(panel) => {
          if (panel) panelPaths.set(panel, path);
        }}
        onEscapeKeyDown={(event) => {
          if (!dismissible) return event.preventDefault();
          onEscapeKeyDown?.(event);
        }}
        onInteractOutside={(event) => {
          if (!dismissible) return event.preventDefault();
          onInteractOutside?.(event);
        }}
        onCloseAutoFocus={(event) => {
          const back = path.find((element) => element.isConnected);
          if (!back) return;
          event.preventDefault();
          if (back.matches("main")) {
            // Only while it has the focus: a click on text would focus it too, and Tab would then
            // go on from the top of the page.
            back.tabIndex = -1;
            back.addEventListener("blur", releaseFocus, { once: true });
            back.addEventListener("pointerdown", releaseFocus, { once: true });
          }
          // The page cannot scroll under a modal, so nothing to bring into view; `<main>` can be
          // taller than the window.
          back.focus({ preventScroll: true });
        }}
        {...props}
      >
        {children}
        {dismissible && (
          <Primitive.Close asChild>
            <Button variant="ghost" size="icon" aria-label="Close" className="absolute top-3.5 right-3.5">
              <X />
            </Button>
          </Primitive.Close>
        )}
      </Primitive.Content>
    </Primitive.Portal>
  );
}

export function DialogContent({
  className,
  ...props
}: ComponentProps<typeof ModalPanel>) {
  return (
    <ModalPanel
      className={cn(
        "top-1/2 left-1/2 max-h-[calc(100dvh-32px)] w-[calc(100vw-32px)] max-w-120 -translate-1/2 animate-fade-in rounded-xl border",
        className,
      )}
      {...props}
    />
  );
}

export function DialogTitle({ className, ...props }: ComponentProps<typeof Primitive.Title>) {
  return <Primitive.Title className={cn("pr-8 text-title font-semibold wrap-anywhere", className)} {...props} />;
}

export function DialogDescription({
  className,
  ...props
}: ComponentProps<typeof Primitive.Description>) {
  return <Primitive.Description className={cn("text-body text-muted", className)} {...props} />;
}

export function DialogFooter({ className, ...props }: ComponentProps<"div">) {
  return <div className={cn("flex flex-wrap justify-end gap-2", className)} {...props} />;
}
