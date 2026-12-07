import process from "node:process";
import { fileURLToPath, URL } from "node:url";
import { defineConfig, devices } from "@playwright/test";

const PEER_START_MS = 300_000;
const PEER_IDLE_MS = 10_000;
const PAGE_START_MS = 120_000;
const TEST_TIMEOUT_MS = 120_000;
const SHUTDOWN_GRACE_MS = 5_000;
const REPOSITORY_ROOT = fileURLToPath(new URL("../../../../", import.meta.url));
const gracefulShutdown = { signal: "SIGTERM", timeout: SHUTDOWN_GRACE_MS };

export default defineConfig({
  testDir: "test",
  testMatch: "**/*.e2e.ts",
  forbidOnly: Boolean(process.env.CI),
  retries: 0,
  timeout: TEST_TIMEOUT_MS,
  reporter: "list",
  use: { trace: "retain-on-failure" },
  projects: [
    { name: "chromium", use: { ...devices["Desktop Chrome"] } },
    { name: "firefox", use: { ...devices["Desktop Firefox"] } },
    { name: "webkit", use: { ...devices["Desktop Safari"] } },
  ],
  webServer: [
    {
      name: "ts-peer",
      command: "cargo run --locked --quiet -p pavia-server --example ts-peer",
      cwd: REPOSITORY_ROOT,
      env: { PAVIA_ADDR: "127.0.0.1:0", PAVIA_IDLE_MS: String(PEER_IDLE_MS) },
      wait: { stdout: /^listening (?<pavia_ts_peer_url>ws:\/\/127\.0\.0\.1:\d+\/rt)$/m },
      timeout: PEER_START_MS,
      gracefulShutdown,
      reuseExistingServer: false,
    },
    {
      name: "page",
      command: "vite build && vite preview --host 127.0.0.1 --port 0 --strictPort",
      wait: { stdout: /Local:\s+(?<pavia_e2e_page_url>http:\/\/127\.0\.0\.1:\d+\/)/ },
      timeout: PAGE_START_MS,
      gracefulShutdown,
      reuseExistingServer: false,
    },
  ],
});
