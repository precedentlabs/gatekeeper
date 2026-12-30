/** What tests of components with queries share. */
import { QueryClientProvider } from "@tanstack/react-query";
import { act } from "@testing-library/react";
import type { ReactNode } from "react";

import { queryClient } from "./api/query";
import { type Base, ScopeContext } from "./api/scope";

/** The `wrapper` to render with the app's queries, as on a page below `base`. */
export const inScope = (base: Base = "admin/") =>
  function Scope({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>
        <ScopeContext value={base}>{children}</ScopeContext>
      </QueryClientProvider>
    );
  };

/** What is on screen is loaded again, as when the window gets the focus. */
export const reload = () =>
  act(async () => {
    await queryClient.refetchQueries();
    // The queries tell the page in a timer of their own.
    await new Promise((done) => setTimeout(done));
  });
