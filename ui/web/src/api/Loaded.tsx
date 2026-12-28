import type { UseQueryResult } from "@tanstack/react-query";
import { Button } from "@gatekeeper/shared/components/button";
import type { ReactNode } from "react";

import type { ApiError } from "./client";

type LoadedProps<T> = { query: UseQueryResult<T, ApiError>; children: (data: T) => ReactNode };

/**
 * Shows the data once it is there and a placeholder before. A failure shows with a retry, above
 * the data of an earlier answer if there is one, which keeps its place and so its state.
 */
export function Loaded<T>({ query, children }: LoadedProps<T>) {
  if (query.isPending) {
    return (
      <div role="status" className="h-24 animate-pulse rounded-xl bg-hairline-faint">
        <span className="sr-only">Loading</span>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-5">
      {query.isError && (
        <div role="alert" className="flex items-center gap-3 rounded-xl border border-danger/35 bg-danger/8 px-5 py-3">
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
