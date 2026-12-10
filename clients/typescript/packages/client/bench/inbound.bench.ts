/**
 * Benchmarks of the client as callee (spec 8.8, 9.1), run with `pnpm run bench`: a server CALL
 * dispatched to a synchronous handler (decode the arguments, run, encode RESULT), one whose unit
 * result the handler leaves undefined (answered null by the runtime), one whose handler throws a
 * StatusError (answered with ERROR through `errorFrame`), a CALL whose handler waits on its signal
 * stopped by CANCEL or by its deadline (answered CANCELLED or DEADLINE_EXCEEDED once the handler
 * settles), a CALL whose deadline passes before its deferred handler start (answered
 * DEADLINE_EXCEEDED, the handler never run), a CALL to an unregistered method (refused
 * UNIMPLEMENTED before dispatch), one whose handler lets through the refusal of a call it makes
 * (answered the generic INTERNAL), a NOTIFY run through the lane queue, one with 64 metadata
 * entries, one to an unregistered method (logged once, then only looked up), one whose handler
 * throws (logged 5 times, then only counted) timed until the NOTIFY queued behind it has run, and a
 * burst of 10000 NOTIFYs queued at once and drained in order. The registry is built with closures
 * in the form generated code uses.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import {
  type CallSignature,
  DEFAULT_DATA_LIMITS,
  encodeData,
  type Frame,
  Handlers,
  type Notify,
  type NotifySignature,
  StatusCode,
  StatusError,
} from "../src/index.js";
import { Calls } from "../src/calls.js";
import { Inbound, inboundOptions } from "../src/inbound.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const DENY: CallSignature = { method: "chat/deny", params: ["string"], returns: "bool", types: {} };
const WAIT: CallSignature = { method: "chat/wait", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/systemNotice", params: ["string"], types: {} };
const FAIL: NotifySignature = { method: "chat/fail", params: ["string"], types: {} };
const RELAY: CallSignature = { method: "chat/relay", params: ["string"], returns: "bool", types: {} };
const LOOKUP: CallSignature = { method: "users/lookup", params: [], returns: "bool", types: {} };
const LEAVE: CallSignature = { method: "chat/leave", params: ["string"], returns: "unit", types: {} };

const ended = new Calls({
  codec: "cbor",
  dataLimits: DEFAULT_DATA_LIMITS,
  maxCalls: 1n,
  ended: true,
  sequenced: false,
  streams: false,
  open: () => ({ id: undefined }),
  send: () => {},
  withdraw: () => false,
  flush: () => {},
  now: () => 0,
  sendWindow: () => undefined,
  defer: (task) => task(),
});

let answered: (frame: Frame) => void = () => {};
let noticed: () => void = () => {};

const impl = {
  confirm: (prompt: string) => prompt.length > 0,
  deny: (prompt: string): boolean => {
    throw new StatusError(StatusCode.NOT_FOUND, `no answer to ${prompt}`);
  },
  wait: (prompt: string, signal: AbortSignal) =>
    new Promise<boolean>((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true })),
  systemNotice: (text: string) => {
    if (text.length > 0) noticed();
  },
  fail: (text: string): void => {
    throw new RangeError(text);
  },
  leave: (room: string): void => {
    if (room.length === 0) noticed();
  },
};

const handlers = new Handlers()
  .call(CONFIRM, (args) => impl.confirm(args[0] as string))
  .call(DENY, (args) => impl.deny(args[0] as string))
  .call(WAIT, (args, context) => impl.wait(args[0] as string, context.signal))
  .call(RELAY, () => ended.call(LOOKUP, []))
  .call(LEAVE, (args) => impl.leave(args[0] as string))
  .notify(NOTICE, (args) => impl.systemNotice(args[0] as string))
  .notify(FAIL, (args) => impl.fail(args[0] as string));

const inbound = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    ended: false,
    send: (_stream: number, frame: Frame) => {
      if (frame.type === "RESULT" || frame.type === "ERROR") answered(frame);
    },
    sendWindow: () => undefined,
    discard: () => {},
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
    const done = new Promise<void>((resolve) => (answered = () => resolve()));
    stream += 2;
    inbound.receive(stream, CALL);
    await done;
  }).run();
});

const LEAVING: Frame = { type: "CALL", method: "chat/leave", shape: 0n, data: ARGS };

test("inbound/call/unit", async ({ bench }) => {
  await bench("inbound/call/unit", async () => {
    const done = new Promise<void>((resolve, reject) => {
      answered = (frame) => {
        if (frame.type === "RESULT") resolve();
        else reject(new Error(`expected RESULT, got ${frame.type}`));
      };
    });
    stream += 2;
    inbound.receive(stream, LEAVING);
    await done;
  }).run();
});

const DENIED: Frame = { type: "CALL", method: "chat/deny", shape: 0n, data: ARGS };

test("inbound/call/error", async ({ bench }) => {
  await bench("inbound/call/error", async () => {
    const done = new Promise<void>((resolve) => (answered = () => resolve()));
    stream += 2;
    inbound.receive(stream, DENIED);
    await done;
  }).run();
});

function erred(code: StatusCode): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    answered = (frame) => {
      if (frame.type === "ERROR" && frame.code === BigInt(code)) resolve();
      else reject(new Error(`expected ERROR ${code}, got ${frame.type}`));
    };
  });
}

const WAITING: Frame = { type: "CALL", method: "chat/wait", shape: 0n, data: ARGS };
const CANCEL: Frame = { type: "CANCEL" };

test("inbound/call/cancel", async ({ bench }) => {
  await bench("inbound/call/cancel", async () => {
    const done = erred(StatusCode.CANCELLED);
    stream += 2;
    inbound.receive(stream, WAITING);
    inbound.receive(stream, CANCEL);
    await done;
  }).run();
});

const TIMED: Frame = { ...WAITING, deadline: 10n };

test("inbound/call/deadline", async ({ bench }) => {
  await bench("inbound/call/deadline", async () => {
    const done = erred(StatusCode.DEADLINE_EXCEEDED);
    stream += 2;
    inbound.receive(stream, TIMED);
    inbound.expire(10);
    await done;
  }).run();
});

let lateClock = 0;

const late = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    ended: false,
    send: (_stream: number, frame: Frame) => answered(frame),
    sendWindow: () => undefined,
    discard: () => {},
    defer: (task) => queueMicrotask(task),
    now: () => lateClock,
    warn: () => {},
  },
  { ...inboundOptions({ handlers }, undefined), maxCalls: 1n },
);

const LATE: Frame = { ...CALL, deadline: 10n };

test("inbound/call/late", async ({ bench }) => {
  await bench("inbound/call/late", async () => {
    const done = erred(StatusCode.DEADLINE_EXCEEDED);
    stream += 2;
    lateClock = 0;
    late.receive(stream, LATE);
    lateClock = 10;
    await done;
  }).run();
});

const MISSING: Frame = { type: "CALL", method: "chat/missing", shape: 0n, data: ARGS };

test("inbound/call/refused", async ({ bench }) => {
  await bench("inbound/call/refused", async () => {
    const done = erred(StatusCode.UNIMPLEMENTED);
    stream += 2;
    inbound.receive(stream, MISSING);
    await done;
  }).run();
});

const RELAYED: Frame = { type: "CALL", method: "chat/relay", shape: 0n, data: ARGS };

test("inbound/call/relayed", async ({ bench }) => {
  await bench("inbound/call/relayed", async () => {
    const done = erred(StatusCode.INTERNAL);
    stream += 2;
    inbound.receive(stream, RELAYED);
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

const META: Notify = { ...NOTIFY, meta: new Map(Array.from({ length: 64 }, (_, i) => [`key-${i}`, "value"])) };

test("inbound/notify/meta", async ({ bench }) => {
  await bench("inbound/notify/meta", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(META);
    await done;
  }).run();
});

const UNKNOWN: Notify = { ...NOTIFY, method: "chat/missing" };

test("inbound/notify/unknown", async ({ bench }) => {
  await bench("inbound/notify/unknown", () => {
    inbound.notify(UNKNOWN);
  }).run();
});

const FAILING: Notify = { ...NOTIFY, method: "chat/fail" };

test("inbound/notify/failed", async ({ bench }) => {
  await bench("inbound/notify/failed", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(FAILING);
    inbound.notify(NOTIFY);
    await done;
  }).run();
});

const BURST = 10_000;

const queued = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    ended: false,
    send: () => {},
    sendWindow: () => undefined,
    discard: () => {},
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
