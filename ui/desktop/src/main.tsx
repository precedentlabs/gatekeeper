import "@gatekeeper/shared/theme.css";

import { Toaster } from "@gatekeeper/shared/components/toast";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
    <Toaster />
  </StrictMode>,
);
