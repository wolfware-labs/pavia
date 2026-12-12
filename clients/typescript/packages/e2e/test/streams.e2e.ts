import process from "node:process";
import { expect, test } from "@playwright/test";

const NORMAL_CLOSE = { kind: "closed", by: "local", code: 0 };
const PEER_IDLE_MS = "10000";

function required(name: string): string {
  const value = process.env[name];
  if (value === undefined || value === "") {
    throw new Error(`${name} is not set: the web servers of playwright.config.mjs print it`);
  }
  return value;
}

test.describe("streams against the Rust server (crates/pavia-server/examples/ts-peer.rs)", () => {
  const pageErrors: string[] = [];
  let peerUrl = "";

  test.beforeEach(async ({ page }) => {
    peerUrl = required("PAVIA_TS_PEER_URL");
    const pageUrl = required("PAVIA_E2E_PAGE_URL");
    pageErrors.length = 0;
    page.on("pageerror", (error) => pageErrors.push(error.message));
    await page.goto(pageUrl);
    await page.waitForFunction(() => "e2e" in window);
  });

  test.afterEach(() => {
    expect(pageErrors).toEqual([]);
  });

  test("streams peer/count to the end, then leaves a second stream half way with break", async ({ page }) => {
    const run = await page.evaluate((url) => window.e2e.countAndBreak(url), peerUrl);
    expect(run.idle).toEqual(PEER_IDLE_MS);
    expect(run.all).toEqual(["1", "2", "3", "4", "5"]);
    expect([run.half.length, run.half.at(-1)]).toEqual([500, "500"]);
    expect(run.again).toEqual(["1", "2"]);
    expect(run.ending).toEqual(NORMAL_CLOSE);
  });

  test("streams past the 64 KiB starting credit on CREDIT grants, then streams again", async ({ page }) => {
    const run = await page.evaluate((url) => window.e2e.pastCredit(url), peerUrl);
    expect([run.count, run.last]).toEqual([25_000, "25000"]);
    expect(run.again).toEqual(["1", "2"]);
    expect(run.ending).toEqual(NORMAL_CLOSE);
  });

  test("uploads past the server's starting credit, then uploads again", async ({ page }) => {
    const run = await page.evaluate((url) => window.e2e.upload(url), peerUrl);
    expect([run.taken, run.again]).toEqual(["300", "3"]);
    expect(run.ending).toEqual(NORMAL_CLOSE);
  });

  test("echoes past both starting credits, then echoes again", async ({ page }) => {
    const run = await page.evaluate((url) => window.e2e.echo(url), peerUrl);
    expect([run.echoed, run.again]).toEqual([300, 3]);
    expect(run.mismatches).toEqual([]);
    expect(run.ending).toEqual(NORMAL_CLOSE);
  });
});
