import type { UseQueryResult } from "@tanstack/react-query";
import { Button } from "@gatekeeper/shared/components/button";
import type { ReactNode } from "react";

import type { ApiError } from "./client";

type LoadedProps<T> = { query: UseQueryResult<T, ApiError>; children: (data: T) => ReactNode };

/** Shows the data once it is there, a placeholder before, or the failure with a retry. */
export function Loaded<T>({ query, children }: LoadedProps<T>) {
  if (query.data !== undefined) return children(query.data);
  if (query.isPending) {
    return (
      <div role="status" className="h-24 animate-pulse rounded-xl bg-hairline-faint">
        <span className="sr-only">Loading</span>
      </div>
    );
  }
  return (
    <div role="alert" className="flex items-center gap-3 rounded-xl border border-danger/35 bg-danger/8 px-5 py-3">
      <span className="text-danger">{query.error?.message}</span>
      <Button size="small" className="ml-auto" onClick={() => void query.refetch()}>
        Try again
      </Button>
    </div>
  );
}
