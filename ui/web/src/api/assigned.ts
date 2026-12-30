import type { AssignedProvider } from "@gatekeeper/shared/api";
import { useQuery } from "@tanstack/react-query";
import { useContext } from "react";

import { api } from "./client";
import { ScopeContext, useIsService } from "./scope";

/**
 * The global providers as the organization of the page sees them, withdrawn ones included. On the
 * service's own pages there are none, and nothing is asked: there they are its own providers.
 */
export function useAssignedProviders() {
  const path = `${useContext(ScopeContext)}assigned-providers`;
  const isOfService = useIsService();
  return useQuery({
    queryKey: [path],
    queryFn: ({ signal }) =>
      isOfService
        ? Promise.resolve<AssignedProvider[]>([])
        : api.get<AssignedProvider[]>(path, signal),
  });
}
