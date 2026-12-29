import { cn } from "@gatekeeper/shared/cn";
import { CircleAlert, ShieldAlert, TriangleAlert } from "lucide-react";
import type { ReactNode } from "react";

const TONES = {
  warning: { icon: TriangleAlert, box: "border-warning/40 bg-warning/8", ink: "text-warning" },
  danger: { icon: CircleAlert, box: "border-danger/40 bg-danger/8", ink: "text-danger" },
  /** Someone may be attacking; never for a plain failure. */
  security: { icon: ShieldAlert, box: "border-2 border-danger bg-danger/12", ink: "text-danger" },
};

type NoticeProps = {
  tone: keyof typeof TONES;
  title: string;
  action?: ReactNode;
  children: ReactNode;
};

/** A problem and what to do about it. */
export function Notice({ tone, title, action, children }: NoticeProps) {
  const { icon: Icon, box, ink } = TONES[tone];
  return (
    <div role="alert" className={cn("flex items-start gap-2.5 rounded-lg border px-3 py-2.5", box)}>
      <Icon className={cn("mt-px size-4", ink)} />
      <div className="flex min-w-0 flex-1 flex-col items-start gap-1">
        <p className={cn("font-semibold", ink)}>{title}</p>
        {children}
        {action !== undefined && <div className="mt-1">{action}</div>}
      </div>
    </div>
  );
}
