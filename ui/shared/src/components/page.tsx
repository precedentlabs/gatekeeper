import { type ReactNode, useEffect } from "react";

type PageProps = {
  title: string;
  /** Range select, refresh or the page's main action, at the right of the title. */
  actions?: ReactNode;
  children: ReactNode;
};

/** The content column of one page: header row, then blocks 20px apart. */
export function Page({ title, actions, children }: PageProps) {
  useEffect(() => {
    document.title = `${title} · GateKeeper`;
  }, [title]);
  return (
    <div className="flex flex-col gap-5">
      <header className="flex min-h-9 flex-wrap items-center gap-3">
        <h1 className="min-w-0 text-headline font-semibold wrap-anywhere">{title}</h1>
        <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>
      </header>
      {children}
    </div>
  );
}
