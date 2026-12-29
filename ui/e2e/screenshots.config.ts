import { defineConfig, devices } from "@playwright/test";

/**
 * Writes the screenshots of README.md into docs/assets/, from the demo server on its usual ports,
 * which have to be free:
 *
 *   npm run screenshots --workspace @gatekeeper/e2e --prefix ui
 */
export default defineConfig({
  testDir: "screenshots",
  outputDir: "test-results",
  reporter: "list",
  webServer: {
    command: "cargo run --quiet -p gatekeeper --example demo",
    // The admin tunnel, the last thing the demo opens. A server that is already there is never
    // photographed: it could be a real one.
    url: "http://127.0.0.1:8081/gatekeeper/",
    reuseExistingServer: false,
    timeout: 600_000,
    gracefulShutdown: { signal: "SIGINT", timeout: 5000 },
  },
  use: {
    ...devices["Desktop Chrome"],
    viewport: { width: 1280, height: 820 },
    deviceScaleFactor: 2,
    locale: "en-US",
    timezoneId: "Europe/Berlin",
    contextOptions: { reducedMotion: "reduce" },
  },
  projects: [
    { name: "light", use: { colorScheme: "light" } },
    { name: "dark", use: { colorScheme: "dark" } },
  ],
});
