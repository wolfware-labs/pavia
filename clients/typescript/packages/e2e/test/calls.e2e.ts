import { expect } from "@playwright/test";
import { NORMAL_CLOSE, scenario, test } from "./levels.js";

test("negotiates a CBOR session and closes normally", scenario("session", "Core"), async ({ page, peerUrl }) => {
  expect(await page.evaluate(() => "session" in window.e2e)).toBe(true);
  const run = await page.evaluate((url) => window.e2e.session(url), peerUrl);
  expect(run).toEqual({ version: "1", codec: "cbor", ending: expect.objectContaining(NORMAL_CLOSE) });
});

test("answers a reverse call and receives a notification", scenario("ask", "Core", "Server calls"), async ({ page, peerUrl }) => {
  expect(await page.evaluate(() => "ask" in window.e2e)).toBe(true);
  const run = await page.evaluate((url) => window.e2e.ask(url), peerUrl);
  expect(run).toEqual({
    codec: "cbor",
    confirmed: ["proceed?"],
    notified: ["proceed?"],
    answer: true,
    ending: expect.objectContaining(NORMAL_CLOSE),
  });
});
