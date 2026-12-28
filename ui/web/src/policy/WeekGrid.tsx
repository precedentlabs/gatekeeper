import type { TimeWindow } from "@gatekeeper/shared/api";
import { cn } from "@gatekeeper/shared/cn";
import { Button } from "@gatekeeper/shared/components/button";
import { Input } from "@gatekeeper/shared/components/input";
import { Plus, Trash2 } from "lucide-react";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";

import { DAY_NAMES, shortDay } from "./describe";
import { DAYS, clock, isWholeHours, toHours, toWindows } from "./week";

const HOURS = Array.from({ length: 24 }, (_, hour) => hour);

const ARROWS: Record<string, [days: number, hours: number]> = {
  ArrowUp: [-1, 0],
  ArrowDown: [1, 0],
  ArrowLeft: [0, -1],
  ArrowRight: [0, 1],
};

const NEW_EXACT: TimeWindow = {
  days: ["mon", "tue", "wed", "thu", "fri"],
  from: "08:30",
  to: "17:30",
};

/** A rectangle of hours that is being opened or closed; `from` and `to` are hours of the week. */
type Stroke = { from: number; to: number; open: boolean };

const between = (value: number, a: number, b: number) =>
  value >= Math.min(a, b) && value <= Math.max(a, b);

const covers = ({ from, to }: Stroke, index: number) =>
  between(Math.floor(index / 24), Math.floor(from / 24), Math.floor(to / 24)) &&
  between(index % 24, from % 24, to % 24);

type WeekGridProps = {
  /** Read once; the grid keeps its own state from then on. */
  defaultValue: TimeWindow[];
  timezone: string;
  onChange: (windows: TimeWindow[]) => void;
};

/** Edits time windows: full hours in a week grid, all others as rows with exact times. */
export function WeekGrid({ defaultValue, timezone, onChange }: WeekGridProps) {
  const [hours, setHours] = useState(() => toHours(defaultValue.filter(isWholeHours)));
  // A row stays a row while its times pass through full hours.
  const [exact, setExact] = useState(() => defaultValue.filter((w) => !isWholeHours(w)));
  const [stroke, setStroke] = useState<Stroke | null>(null);
  const [current, setCurrent] = useState(0);
  const grid = useRef<HTMLDivElement>(null);

  const exactHours = toHours(exact);

  function changeHours(next: readonly boolean[]) {
    setHours(next);
    onChange([...toWindows(next), ...exact]);
  }

  function changeExact(next: TimeWindow[]) {
    setExact(next);
    onChange([...toWindows(hours), ...next]);
  }

  const paint = (area: Stroke) =>
    changeHours(hours.map((open, index) => (covers(area, index) ? area.open : open)));

  // The pointer may be released anywhere.
  useEffect(() => {
    if (!stroke) return;
    const finish = () => {
      setStroke(null);
      paint(stroke);
    };
    const cancel = () => setStroke(null);
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", cancel);
    return () => {
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", cancel);
    };
  });

  function move(event: KeyboardEvent, index: number) {
    const step = ARROWS[event.key];
    if (!step) return;
    event.preventDefault();
    const day = Math.floor(index / 24) + step[0];
    const hour = (index % 24) + step[1];
    if (!between(day, 0, 6) || !between(hour, 0, 23)) return;
    const next = day * 24 + hour;
    setCurrent(next);
    grid.current?.querySelector<HTMLElement>(`[data-hour="${next}"]`)?.focus();
    if (event.shiftKey) paint({ from: next, to: next, open: hours[index]! });
  }

  return (
    <div className="flex w-full flex-col gap-2">
      <div
        ref={grid}
        role="grid"
        aria-label="Open hours of the week"
        className="flex touch-none flex-col gap-px select-none"
      >
        <div aria-hidden className="grid grid-cols-[32px_repeat(4,1fr)] text-micro text-muted">
          <span />
          {[0, 6, 12, 18].map((hour) => (
            <span key={hour}>{clock(hour)}</span>
          ))}
        </div>
        {DAYS.map((day, row) => {
          const wholeDay = { from: row * 24, to: row * 24 + 23 };
          const open = HOURS.every((hour) => hours[wholeDay.from + hour]);
          return (
            <div key={day} role="row" className="grid grid-cols-[32px_repeat(24,1fr)] gap-px">
              <div role="rowheader">
                <button
                  type="button"
                  aria-label={`${DAY_NAMES[day]}, whole day`}
                  aria-pressed={open}
                  onClick={() => paint({ ...wholeDay, open: !open })}
                  className="cursor-pointer text-micro text-muted hover:text-text"
                >
                  {shortDay(day)}
                </button>
              </div>
              {HOURS.map((hour) => {
                const index = wholeDay.from + hour;
                const isOpen = stroke && covers(stroke, index) ? stroke.open : hours[index]!;
                return (
                  <button
                    key={hour}
                    type="button"
                    role="gridcell"
                    data-hour={index}
                    tabIndex={index === current ? 0 : -1}
                    aria-label={`${DAY_NAMES[day]} ${clock(hour)}`}
                    aria-selected={isOpen}
                    title={`${shortDay(day)} ${clock(hour)}–${clock(hour + 1)}`}
                    className={cn(
                      "h-5 cursor-pointer bg-text/8 hover:bg-text/16 focus-visible:z-10 focus-visible:outline-offset-1",
                      hour === 0 && "rounded-l-sm",
                      hour === 23 && "rounded-r-sm",
                      hour % 6 === 0 && hour > 0 && "border-l border-hairline-strong",
                      exactHours[index] && "bg-accent/35 hover:bg-accent/45",
                      isOpen && "bg-accent hover:bg-accent-hover",
                    )}
                    onPointerDown={(event) => {
                      if (event.button !== 0) return;
                      // Touch would keep all events on the first cell.
                      const { currentTarget, pointerId } = event;
                      if (currentTarget.hasPointerCapture(pointerId)) {
                        currentTarget.releasePointerCapture(pointerId);
                      }
                      setCurrent(index);
                      setStroke({ from: index, to: index, open: !hours[index] });
                    }}
                    onPointerEnter={() => stroke && setStroke({ ...stroke, to: index })}
                    // Keyboards and screen readers click without a pointer.
                    onClick={(event) => {
                      if (event.detail === 0) paint({ from: index, to: index, open: !hours[index] });
                    }}
                    onKeyDown={(event) => move(event, index)}
                  />
                );
              })}
            </div>
          );
        })}
      </div>
      <p className="text-label text-muted">
        Drag over hours to open or close them. Times are in{" "}
        <span className="font-medium text-text">{timezone}</span>.
      </p>
      {!hours.includes(true) && exact.length === 0 && (
        <p className="text-label text-warning">Never open. Choose at least one hour.</p>
      )}
      {exact.map((window, i) => {
        const change = (next: Partial<TimeWindow>) =>
          changeExact(exact.map((other, j) => (j === i ? { ...other, ...next } : other)));
        return (
          <fieldset key={i} className="flex flex-col gap-1.5 rounded-md border p-2">
            <legend className="sr-only">Exact times {i + 1}</legend>
            <div className="flex gap-1">
              {DAYS.map((day) => {
                const on = window.days.includes(day);
                return (
                  <button
                    key={day}
                    type="button"
                    aria-label={DAY_NAMES[day]}
                    aria-pressed={on}
                    disabled={on && window.days.length === 1}
                    onClick={() =>
                      change({ days: DAYS.filter((d) => window.days.includes(d) !== (d === day)) })
                    }
                    className={cn(
                      "h-6 flex-1 cursor-pointer rounded-sm text-micro font-medium disabled:cursor-default",
                      on ? "bg-accent text-accent-ink" : "bg-text/8 text-muted hover:text-text",
                    )}
                  >
                    {shortDay(day)}
                  </button>
                );
              })}
            </div>
            <div className="flex items-center gap-1.5">
              {(["from", "to"] as const).map((end) => (
                <Input
                  key={end}
                  type="time"
                  required
                  aria-label={end === "from" ? "From" : "To"}
                  value={window[end]}
                  // Empty while a part of the time is missing.
                  onChange={({ target }) => target.value && change({ [end]: target.value })}
                />
              ))}
              <Button
                variant="ghost"
                size="icon"
                aria-label="Remove these times"
                onClick={() => changeExact(exact.filter((_, j) => j !== i))}
              >
                <Trash2 />
              </Button>
            </div>
          </fieldset>
        );
      })}
      <Button size="small" className="self-start" onClick={() => changeExact([...exact, NEW_EXACT])}>
        <Plus />
        Add exact times
      </Button>
    </div>
  );
}
