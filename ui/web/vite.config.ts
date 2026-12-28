import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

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
});
