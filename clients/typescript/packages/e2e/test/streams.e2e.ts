import { randomUUID } from "node:crypto";
import { expect } from "@playwright/test";
import { NORMAL_CLOSE, scenario, test } from "./levels.js";

const PEER_IDLE_MS = "10000";
const WINDOW_BYTES = 65_536;
const ITEM_DATA_BYTES = 16_384;
const ITEMS = 40;
const ITEM_BYTES = 16_381;

test.describe("streams against the Rust server (crates/pavia-server/examples/ts-peer.rs)", () => {
  test(
    "streams peer/count to the end, then leaves a second stream half way with break",
    scenario("count-and-break", "Streaming"),
    async ({ page, peerUrl }) => {
      const run = await page.evaluate((url) => window.e2e.countAndBreak(url), peerUrl);
      expect(run.idle).toEqual(PEER_IDLE_MS);
      expect(run.all).toEqual(["1", "2", "3", "4", "5"]);
      expect([run.half.length, run.half.at(-1)]).toEqual([500, "500"]);
      expect(run.again).toEqual(["1", "2"]);
      expect(run.ending).toEqual(NORMAL_CLOSE);
    },
  );

  test(
    "streams past the 64 KiB starting credit on CREDIT grants, then streams again",
    scenario("past-credit", "Streaming"),
    async ({ page, peerUrl }) => {
      const run = await page.evaluate((url) => window.e2e.pastCredit(url), peerUrl);
      expect([run.count, run.last]).toEqual([25_000, "25000"]);
      expect(run.again).toEqual(["1", "2"]);
      expect(run.ending).toEqual(NORMAL_CLOSE);
    },
  );

  test(
    "uploads past the server's starting credit, then uploads again",
    scenario("upload", "Streaming"),
    async ({ page, peerUrl }) => {
      const run = await page.evaluate((url) => window.e2e.upload(url), peerUrl);
      expect([run.taken, run.again]).toEqual(["300", "3"]);
      expect(run.ending).toEqual(NORMAL_CLOSE);
    },
  );

  test(
    "echoes past both starting credits, then echoes again",
    scenario("echo", "Streaming"),
    async ({ page, peerUrl }) => {
      const run = await page.evaluate((url) => window.e2e.echo(url), peerUrl);
      expect([run.echoed, run.again]).toEqual([300, 3]);
      expect(run.mismatches).toEqual([]);
      expect(run.ending).toEqual(NORMAL_CLOSE);
    },
  );

  /**
   * The server may hold one more ITEM per stream than this counts: the latest one short of credit, parked until a
   * CREDIT covers it. The probe counts only the ITEMs the session admitted under credit.
   */
  const SLOW_CONSUMER =
    "keeps what the server admitted and a 100 ms per item consumer has not pulled at or below the 64 KiB window";

  test(
    SLOW_CONSUMER,
    scenario("slow-consumer", "Streaming"),
    async ({ page, peerUrl }) => {
      const tag = randomUUID();
      const run = await page.evaluate(([url, flood]) => window.e2e.slowConsumer(url, flood), [peerUrl, tag] as const);
      expect([run.samples.length, run.items, run.sizes]).toEqual([ITEMS, ITEMS, [ITEM_BYTES]]);
      expect(run.samples.filter((ahead) => ahead * ITEM_DATA_BYTES > WINDOW_BYTES)).toEqual([]);
      expect(Math.max(...run.samples)).toBe(WINDOW_BYTES / ITEM_DATA_BYTES);
      expect(run.ending).toEqual(NORMAL_CLOSE);
    },
  );
});
