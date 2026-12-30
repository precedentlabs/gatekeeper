import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  base: "/gatekeeper/",
  plugins: [react(), tailwindcss()],
  server: {
    proxy: {
      // The local port of a connected tunnel. `Host` stays the dev server's, because the server
      // rejects an `Origin` that differs from it.
      "/gatekeeper/api": {
        target: `http://127.0.0.1:${process.env.GATEKEEPER_PORT ?? "8080"}`,
        changeOrigin: false,
      },
    },
  },
  // Whole forms are filled in by some tests; on a loaded machine that takes longer than the default.
  test: { testTimeout: 20_000, setupFiles: "src/test-setup.ts" },
});
