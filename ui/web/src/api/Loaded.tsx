import type { UseInfiniteQueryResult, UseQueryResult } from "@tanstack/react-query";
import { cn } from "@gatekeeper/shared/cn";
import { Button } from "@gatekeeper/shared/components/button";
import type { ReactNode } from "react";

import type { ApiError } from "./client";

type LoadedProps<T> = {
  query: UseQueryResult<T, ApiError> | UseInfiniteQueryResult<T, ApiError>;
  /** Inside a `flush` card: all but the data keeps the card's side margin. */
  flush?: boolean;
  children: (data: T) => ReactNode;
};

/** Stands where content is about to appear. */
export const Placeholder = ({ flush }: { flush?: boolean }) => (
  <div
    role="status"
    className={cn("h-24 animate-pulse rounded-xl bg-hairline-faint", flush && "mx-5")}
  >
    <span className="sr-only">Loading</span>
  </div>
);

/**
 * Shows the data once it is there and a placeholder before. A failure shows with a retry, above
 * the data of an earlier answer if there is one, which keeps its place and so its state. A failed
 * next page leaves the data current; the control that asked for the page reports it.
 */
export function Loaded<T>({ query, flush, children }: LoadedProps<T>) {
  if (query.isPending) return <Placeholder flush={flush} />;
  const onlyNextPageFailed = "isFetchNextPageError" in query && query.isFetchNextPageError;
  return (
    <div className="flex flex-col gap-5">
      {query.isError && !onlyNextPageFailed && (
        <div
          role="alert"
          className={cn(
            "flex items-center gap-3 rounded-xl border border-danger/35 bg-danger/8 px-5 py-3",
            flush && "mx-5",
          )}
        >
          <p>
            <span className="text-danger">{query.error.message}</span>
            {query.data !== undefined && " What is shown below is not current."}
          </p>
          <Button size="small" className="ml-auto" onClick={() => void query.refetch()}>
            Try again
          </Button>
        </div>
      )}
      {query.data !== undefined && children(query.data)}
    </div>
  );
}
