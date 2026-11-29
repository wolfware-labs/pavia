/**
 * Benchmarks of the client as callee (spec 8.8, 9.1), run with `pnpm run bench`: a server CALL
 * dispatched to a synchronous handler (decode the arguments, run, encode RESULT), one whose handler
 * throws a StatusError (answered with ERROR through `errorFrame`), a NOTIFY run through the lane
 * queue, and a burst of 10000 NOTIFYs queued at once and drained in order. The registry is built
 * with closures in the form generated code uses.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import {
  type CallSignature,
  encodeData,
  type Frame,
  Handlers,
  type Notify,
  type NotifySignature,
  StatusCode,
  StatusError,
} from "../src/index.js";
import { Inbound, inboundOptions } from "../src/inbound.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const DENY: CallSignature = { method: "chat/deny", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/systemNotice", params: ["string"], types: {} };

let answered: () => void = () => {};
let noticed: () => void = () => {};

const impl = {
  confirm: (prompt: string) => prompt.length > 0,
  deny: (prompt: string): boolean => {
    throw new StatusError(StatusCode.NOT_FOUND, `no answer to ${prompt}`);
  },
  systemNotice: (text: string) => {
    if (text.length > 0) noticed();
  },
};

const handlers = new Handlers()
  .call(CONFIRM, (args) => impl.confirm(args[0] as string))
  .call(DENY, (args) => impl.deny(args[0] as string))
  .notify(NOTICE, (args) => impl.systemNotice(args[0] as string));

const inbound = new Inbound(
  {
    codec: "cbor",
    ended: false,
    send: (_stream: number, frame: Frame) => {
      if (frame.type === "RESULT" || frame.type === "ERROR") answered();
    },
    defer: (task) => task(),
    now: () => 0,
    warn: () => {},
  },
  { ...inboundOptions({ handlers }, undefined), maxCalls: 1n },
);

const ARGS = encodeData({ tuple: ["string"] }, {}, ["Delete the room?"], "cbor");
const CALL: Frame = { type: "CALL", method: "chat/confirm", shape: 0n, data: ARGS };
const NOTIFY: Notify = { type: "NOTIFY", method: "chat/systemNotice", data: ARGS };

let stream = -1;

test("inbound/call/unary", async ({ bench }) => {
  await bench("inbound/call/unary", async () => {
    const done = new Promise<void>((resolve) => (answered = resolve));
    stream += 2;
    inbound.receive(stream, CALL);
    await done;
  }).run();
});

const DENIED: Frame = { type: "CALL", method: "chat/deny", shape: 0n, data: ARGS };

test("inbound/call/error", async ({ bench }) => {
  await bench("inbound/call/error", async () => {
    const done = new Promise<void>((resolve) => (answered = resolve));
    stream += 2;
    inbound.receive(stream, DENIED);
    await done;
  }).run();
});

test("inbound/notify/lane", async ({ bench }) => {
  await bench("inbound/notify/lane", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(NOTIFY);
    await done;
  }).run();
});

const BURST = 10_000;

const queued = new Inbound(
  {
    codec: "cbor",
    ended: false,
    send: () => {},
    defer: (task) => queueMicrotask(task),
    now: () => 0,
    warn: () => {},
  },
  inboundOptions({ handlers }, undefined),
);

test("inbound/notify/burst", async ({ bench }) => {
  await bench("inbound/notify/burst", async () => {
    let left = BURST;
    const done = new Promise<void>((resolve) => (noticed = () => --left === 0 && resolve()));
    for (let i = 0; i < BURST; i++) queued.notify(NOTIFY);
    await done;
  }).run();
});
