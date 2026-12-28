import "@gatekeeper/shared/theme.css";

import { Page } from "@gatekeeper/shared/components/page";
import { Toaster } from "@gatekeeper/shared/components/toast";
import { TooltipProvider } from "@gatekeeper/shared/components/tooltip";
import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createBrowserRouter } from "react-router";
import { RouterProvider } from "react-router/dom";

import { queryClient } from "./api/query";
import { routes } from "./routes";
import { Shell } from "./Shell";

const crashed = (
  <Page title="Something went wrong">
    <p className="text-muted">This page could not be shown. Reload to try again.</p>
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
        { errorElement: crashed, children: [...routes, { path: "*", element: notFound }] },
      ],
    },
  ],
  { basename: import.meta.env.BASE_URL },
);

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <TooltipProvider delayDuration={300}>
        <RouterProvider router={router} />
        <Toaster />
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
);
