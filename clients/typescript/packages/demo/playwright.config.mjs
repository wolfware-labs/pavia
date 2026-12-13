import process from "node:process";
import { fileURLToPath, URL } from "node:url";
import { defineConfig, devices } from "@playwright/test";

const DEMO_START_MS = 300_000;
const TEST_TIMEOUT_MS = 60_000;
const SHUTDOWN_GRACE_MS = 5_000;
const CONFIRM_DEADLINE_MS = 2_000;
const REPOSITORY_ROOT = fileURLToPath(new URL("../../../../", import.meta.url));

export default defineConfig({
  testDir: "test",
  testMatch: "**/*.e2e.ts",
  forbidOnly: Boolean(process.env.CI),
  retries: 0,
  workers: 1,
  timeout: TEST_TIMEOUT_MS,
  reporter: "list",
  use: { trace: "retain-on-failure" },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    name: "demo",
    command: "bash scripts/demo.sh",
    cwd: REPOSITORY_ROOT,
    env: { PAVIA_DEMO_PORT: "0", PAVIA_DEMO_CONFIRM_MS: String(CONFIRM_DEADLINE_MS) },
    wait: { stdout: /Local:\s+(?<pavia_demo_page_url>http:\/\/127\.0\.0\.1:\d+\/)/ },
    timeout: DEMO_START_MS,
    gracefulShutdown: { signal: "SIGTERM", timeout: SHUTDOWN_GRACE_MS },
    reuseExistingServer: false,
  },
});
