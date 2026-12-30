import { cn } from "@gatekeeper/shared/cn";

import { useMyBudgets } from "../api/me";
import { INK, monthlyView } from "./view";

/** Names, above every page, the monthly limits whose state is not `ok`. */
export function Banner() {
  const limits = useMyBudgets();
  const alerts = (limits.data ?? []).flatMap((limit) => {
    const { tone, alert } = monthlyView(limit);
    return alert ? [{ id: limit.id, tone, ...alert }] : [];
  });
  // The live region is there before its first notice, which is announced only then. It reads what is
  // added, not a changed text: a used amount grows with every poll. A new state is a new element.
  return (
    <div aria-live="polite" aria-relevant="additions">
      {alerts.length > 0 && (
        <section aria-label="Monthly limits" className="mb-5 flex max-w-[1560px] flex-col gap-2 print:hidden">
          {alerts.map(({ id, tone, Icon, notice }) => (
            <p
              key={`${id} ${tone}`}
              className={cn(
                "flex items-start gap-2.5 rounded-lg border px-4 py-2.5",
                tone === "danger" ? "border-danger/35 bg-danger/8" : "border-warning/35 bg-warning/8",
              )}
            >
              <Icon className={cn("mt-0.5 size-4", INK[tone])} />
              <span className="min-w-0 font-medium wrap-anywhere">{notice}</span>
            </p>
          ))}
        </section>
      )}
    </div>
  );
}
