import "@gatekeeper/shared/theme.css";

import { Button } from "@gatekeeper/shared/components/button";
import { Page } from "@gatekeeper/shared/components/page";
import { Toaster } from "@gatekeeper/shared/components/toast";
import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter } from "react-router";
import { RouterProvider } from "react-router/dom";

import { Placeholder } from "./api/Loaded";
import { queryClient } from "./api/query";
import { routes } from "./routes";
import { Shell } from "./Shell";

/** Mostly a page whose code could not be loaded: its file is gone after an update of the server. */
const failed = (
  <Page title="This page could not be loaded">
    <p className="max-w-[72ch] text-muted">
      GateKeeper was probably updated while this tab was open, or the tunnel is not connected.
      Reloading gets the current version.
    </p>
    <Button variant="primary" className="self-start" onClick={() => window.location.reload()}>
      Reload
    </Button>
  </Page>
);

const notFound = (
  <Page title="Page not found">
    <p className="text-muted">There is no page at this address.</p>
  </Page>
);

const router = createBrowserRouter(
  [
    {
      element: <Shell />,
      children: [
        {
          errorElement: failed,
          hydrateFallbackElement: <Placeholder />,
          children: [...routes, { path: "*", element: notFound }],
        },
      ],
    },
  ],
  { basename: import.meta.env.BASE_URL },
);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
      <Toaster />
    </QueryClientProvider>
  </StrictMode>,
);
