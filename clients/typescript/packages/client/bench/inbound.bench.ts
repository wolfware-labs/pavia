/**
 * Benchmarks of the client as callee (spec 8.8, 9.1), run with `pnpm run bench`: a server CALL
 * dispatched to a synchronous handler (decode the arguments, run, encode RESULT) and a NOTIFY run
 * through the lane queue. The registry is built with closures in the form generated code uses.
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
} from "../src/index.js";
import { Inbound, inboundOptions } from "../src/inbound.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/systemNotice", params: ["string"], types: {} };

let answered: () => void = () => {};
let noticed: () => void = () => {};

const impl = {
  confirm: (prompt: string) => prompt.length > 0,
  systemNotice: (text: string) => {
    if (text.length > 0) noticed();
  },
};

const handlers = new Handlers()
  .call(CONFIRM, (args) => impl.confirm(args[0] as string))
  .notify(NOTICE, (args) => impl.systemNotice(args[0] as string));

const inbound = new Inbound(
  {
    codec: "cbor",
    ended: false,
    send: (_stream: number, frame: Frame) => {
      if (frame.type === "RESULT") answered();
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

test("inbound/notify/lane", async ({ bench }) => {
  await bench("inbound/notify/lane", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(NOTIFY);
    await done;
  }).run();
});
