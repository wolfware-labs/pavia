/**
 * Benchmarks of the session without I/O, run with `pnpm run bench`: a message of 10000 small
 * frames read and its outputs polled, the path every `connection/receive/*` bench reaches through
 * `ClientSession.pollOutput`; and a message of 10000 such frames followed by 10000 PINGs, whose
 * PONGs are polled ahead of the frames.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import { ClientSession, type Frame } from "../src/index.js";
import { concat, message, welcome } from "../test/support.js";

const session = new ClientSession({}, 0);
session.handleInput({ kind: "open" }, 0);
session.handleInput({ kind: "message", data: message(welcome({ hb: 600_000n, idle: 6_000_000n })) }, 0);
while (session.pollOutput() !== undefined);

const ENDS = Array.from({ length: 10_000 }, () => message({ type: "END" } as Frame, 2));
const BURST = concat(ENDS);
const PINGS = Array.from({ length: 10_000 }, () => message({ type: "PING", data: new Uint8Array(0) }));
const BURST_THEN_PINGS = concat([...ENDS, ...PINGS]);

test("session/receive/burst", async ({ bench }) => {
  await bench("session/receive/burst", () => {
    session.handleInput({ kind: "message", data: BURST }, 1);
    while (session.pollOutput() !== undefined);
  }).run();
});

test("session/receive/burst-then-pings", async ({ bench }) => {
  await bench("session/receive/burst-then-pings", () => {
    session.handleInput({ kind: "message", data: BURST_THEN_PINGS }, 1);
    while (session.pollOutput() !== undefined);
  }).run();
});
