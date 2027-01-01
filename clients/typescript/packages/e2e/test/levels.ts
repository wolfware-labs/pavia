import process from "node:process";
import { expect, test as base } from "@playwright/test";

export const NORMAL_CLOSE = { kind: "closed", by: "local", code: 0 };

function required(name: string): string {
  const value = process.env[name];
  if (value === undefined || value === "") {
    throw new Error(`${name} is not set: the web servers of playwright.config.mjs print it`);
  }
  return value;
}

export const test = base.extend<{ peerUrl: string }>({
  peerUrl: async ({ page }, use) => {
    const pageErrors: string[] = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    await page.goto(required("PAVIA_E2E_PAGE_URL"));
    await page.waitForFunction(() => "e2e" in window);
    await use(required("PAVIA_TS_PEER_URL"));
    expect(pageErrors).toEqual([]);
  },
});

type ReportLevel = "Core" | "Streaming" | "Server calls";

export function scenario(id: string, ...levels: ReportLevel[]) {
  return {
    annotation: [
      { type: "case", description: id },
      { type: "binding", description: "ws" },
      { type: "codec", description: "cbor" },
      ...levels.map((description) => ({ type: "level", description })),
    ],
  };
}
