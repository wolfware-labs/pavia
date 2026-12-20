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
 * The `inbound/stream/*` benches run a streaming client method on a host that counts what it is
 * sent and reports each ITEM as left, as the driver does, over 100 items each, and check after
 * the run that the work was done. `server` yields the items of a server stream to END; `client`
 * takes the items of a client stream, grants each one's byte back and answers RESULT; `bidi` echoes
 * the items it reads; `drain` is a bidirectional handler that ends before it reads, so the caller's
 * 100 later ITEMs, delivered in one turn, are granted back in one CREDIT and its END then frees
 * the call; `stopped-reading` is a client-stream handler that takes one item and stops, so the
 * other 99 are granted back and the call is answered at the END; `cancel` stops a server stream whose handler waits, to the ERROR
 * sent after its iterator's `return()` settled; `undecodable` answers an ITEM that does not decode
 * with INVALID_ARGUMENT. `inbound/handlers/register` registers the three streaming kinds on a fresh
 * registry.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import { StatusCode, StatusError } from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  Handlers,
  type NotifySignature,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, encodeData, type Frame, type Notify } from "../src/wire/index.js";
import { Calls } from "../src/calls.js";
import { Inbound, inboundOptions } from "../src/inbound.js";
import { RUN } from "./options.js";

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
  startingCredit: 1_048_575,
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
    startingCredit: 1_048_575,
    ended: false,
    send: (_stream: number, frame: Frame) => {
      if (frame.type === "RESULT" || frame.type === "ERROR") answered(frame);
    },
    sendWindow: () => undefined,
    discard: () => {},
    forget: () => {},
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
  }).run(RUN);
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
  }).run(RUN);
});

const DENIED: Frame = { type: "CALL", method: "chat/deny", shape: 0n, data: ARGS };

test("inbound/call/error", async ({ bench }) => {
  await bench("inbound/call/error", async () => {
    const done = new Promise<void>((resolve) => (answered = () => resolve()));
    stream += 2;
    inbound.receive(stream, DENIED);
    await done;
  }).run(RUN);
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
  }).run(RUN);
});

const TIMED: Frame = { ...WAITING, deadline: 10n };

test("inbound/call/deadline", async ({ bench }) => {
  await bench("inbound/call/deadline", async () => {
    const done = erred(StatusCode.DEADLINE_EXCEEDED);
    stream += 2;
    inbound.receive(stream, TIMED);
    inbound.expire(10);
    await done;
  }).run(RUN);
});

let lateClock = 0;

const late = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    startingCredit: 1_048_575,
    ended: false,
    send: (_stream: number, frame: Frame) => answered(frame),
    sendWindow: () => undefined,
    discard: () => {},
    forget: () => {},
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
  }).run(RUN);
});

const MISSING: Frame = { type: "CALL", method: "chat/missing", shape: 0n, data: ARGS };

test("inbound/call/refused", async ({ bench }) => {
  await bench("inbound/call/refused", async () => {
    const done = erred(StatusCode.UNIMPLEMENTED);
    stream += 2;
    inbound.receive(stream, MISSING);
    await done;
  }).run(RUN);
});

const RELAYED: Frame = { type: "CALL", method: "chat/relay", shape: 0n, data: ARGS };

test("inbound/call/relayed", async ({ bench }) => {
  await bench("inbound/call/relayed", async () => {
    const done = erred(StatusCode.INTERNAL);
    stream += 2;
    inbound.receive(stream, RELAYED);
    await done;
  }).run(RUN);
});

test("inbound/notify/lane", async ({ bench }) => {
  await bench("inbound/notify/lane", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(NOTIFY);
    await done;
  }).run(RUN);
});

const META: Notify = { ...NOTIFY, meta: new Map(Array.from({ length: 64 }, (_, i) => [`key-${i}`, "value"])) };

test("inbound/notify/meta", async ({ bench }) => {
  await bench("inbound/notify/meta", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(META);
    await done;
  }).run(RUN);
});

const UNKNOWN: Notify = { ...NOTIFY, method: "chat/missing" };

test("inbound/notify/unknown", async ({ bench }) => {
  await bench("inbound/notify/unknown", () => {
    inbound.notify(UNKNOWN);
  }).run(RUN);
});

const FAILING: Notify = { ...NOTIFY, method: "chat/fail" };

test("inbound/notify/failed", async ({ bench }) => {
  await bench("inbound/notify/failed", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    inbound.notify(FAILING);
    inbound.notify(NOTIFY);
    await done;
  }).run(RUN);
});

const BURST = 10_000;

const queued = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    startingCredit: 1_048_575,
    ended: false,
    send: () => {},
    sendWindow: () => undefined,
    discard: () => {},
    forget: () => {},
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
  }).run(RUN);
});

const STREAMED = 100;
const FEED: ServerStreamSignature = { method: "chat/feed", params: [], yields: "u32", types: {} };
const UPLOAD: ClientStreamSignature = { method: "chat/upload", params: [], accepts: "u32", returns: "u32", types: {} };
const SKIM: ClientStreamSignature = { method: "chat/skim", params: [], accepts: "u32", returns: "u32", types: {} };
const TALK: BidiStreamSignature = { method: "chat/talk", params: [], accepts: "u32", yields: "u32", types: {} };
const LEAD: BidiStreamSignature = { method: "chat/lead", params: [], accepts: "u32", yields: "u32", types: {} };
const HANG: ServerStreamSignature = { method: "chat/hang", params: [], yields: "u32", types: {} };
const NUMBERS = Array.from({ length: STREAMED }, (_, n) => n % 24);

const wire = { items: 0, ends: 0, credited: 0, results: 0, errors: 0, invalid: 0 };
let wake: () => void = () => {};

function resetWire(): void {
  Object.assign(wire, { items: 0, ends: 0, credited: 0, results: 0, errors: 0, invalid: 0 });
}

async function until(done: () => boolean): Promise<void> {
  while (!done()) await new Promise<void>((resolve) => (wake = resolve));
}

const streaming = new Handlers()
  .serverStream(FEED, () => NUMBERS)
  .clientStream(UPLOAD, async (_, items) => {
    let sum = 0;
    for await (const item of items) sum += item as number;
    return sum;
  })
  .clientStream(SKIM, async (_, items) => {
    for await (const item of items) {
      void item;
      break;
    }
    return 1;
  })
  .bidiStream(TALK, async function* (_, items) {
    for await (const item of items) yield item;
  })
  .bidiStream(LEAD, () => [1])
  .serverStream(HANG, (_, { signal }) =>
    (async function* () {
      yield 1;
      await new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }));
    })(),
  );

const streams = new Inbound(
  {
    codec: "cbor",
    dataLimits: DEFAULT_DATA_LIMITS,
    startingCredit: 1_048_575,
    ended: false,
    send: (callStream: number, frame: Frame) => {
      switch (frame.type) {
        case "ITEM":
          wire.items++;
          streams.left(callStream);
          break;
        case "END":
          wire.ends++;
          break;
        case "CREDIT":
          wire.credited += Number(frame.credit);
          break;
        case "RESULT":
          wire.results++;
          break;
        case "ERROR":
          wire.errors++;
          if (frame.code === BigInt(StatusCode.INVALID_ARGUMENT)) wire.invalid++;
          break;
        default:
          break;
      }
      wake();
    },
    sendWindow: () => 1 << 20,
    discard: () => {},
    forget: () => {},
    defer: (task) => queueMicrotask(task),
    now: () => 0,
    warn: () => {},
  },
  { ...inboundOptions({ handlers: streaming }, undefined), maxCalls: 1_000_000n },
);

let streamed = -1;

function opening(method: string, shape: bigint): { stream: number; call: Frame } {
  streamed += 2;
  return { stream: streamed, call: { type: "CALL", method, shape, data: encodeData({ tuple: [] }, {}, [], "cbor") } };
}

function deliverItems(callStream: number): void {
  for (const n of NUMBERS) streams.receive(callStream, { type: "ITEM", data: encodeData("u32", {}, n, "cbor") });
}

function expected(counts: Partial<typeof wire>, runs: number): void {
  const wrong = Object.entries(counts).filter(([name, each]) => wire[name as keyof typeof wire] !== each * runs);
  if (runs === 0 || wrong.length !== 0) {
    throw new Error(`${runs} runs counted ${JSON.stringify(wire)}, not ${JSON.stringify(counts)} each`);
  }
}

test("inbound/stream/server", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/server", async () => {
    const { stream, call } = opening("chat/feed", 1n);
    runs++;
    streams.receive(stream, call);
    await until(() => wire.ends === runs);
  }).run(RUN);
  expected({ items: STREAMED, ends: 1 }, runs);
});

test("inbound/stream/client", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/client", async () => {
    const { stream, call } = opening("chat/upload", 2n);
    runs++;
    streams.receive(stream, call);
    deliverItems(stream);
    streams.receive(stream, { type: "END" });
    await until(() => wire.results === runs);
  }).run(RUN);
  expected({ credited: STREAMED, results: 1 }, runs);
});

test("inbound/stream/bidi", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/bidi", async () => {
    const { stream, call } = opening("chat/talk", 3n);
    runs++;
    streams.receive(stream, call);
    deliverItems(stream);
    streams.receive(stream, { type: "END" });
    await until(() => wire.ends === runs);
  }).run(RUN);
  expected({ items: STREAMED, credited: STREAMED, ends: 1 }, runs);
});

test("inbound/stream/drain", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/drain", async () => {
    const { stream, call } = opening("chat/lead", 3n);
    runs++;
    streams.receive(stream, call);
    await until(() => wire.ends === runs);
    deliverItems(stream);
    await until(() => wire.credited === runs * STREAMED);
    streams.receive(stream, { type: "END" });
  }).run(RUN);
  expected({ items: 1, ends: 1, credited: STREAMED }, runs);
});

test("inbound/stream/stopped-reading", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/stopped-reading", async () => {
    const { stream, call } = opening("chat/skim", 2n);
    runs++;
    streams.receive(stream, call);
    deliverItems(stream);
    streams.receive(stream, { type: "END" });
    await until(() => wire.results === runs);
  }).run(RUN);
  expected({ credited: STREAMED, results: 1 }, runs);
});

test("inbound/stream/cancel", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/cancel", async () => {
    const { stream, call } = opening("chat/hang", 1n);
    runs++;
    streams.receive(stream, call);
    await until(() => wire.items === runs);
    streams.receive(stream, { type: "CANCEL" });
    await until(() => wire.errors === runs);
  }).run(RUN);
  expected({ items: 1, errors: 1 }, runs);
});

test("inbound/stream/undecodable", async ({ bench }) => {
  resetWire();
  let runs = 0;
  await bench("inbound/stream/undecodable", async () => {
    const { stream, call } = opening("chat/upload", 2n);
    runs++;
    streams.receive(stream, call);
    streams.receive(stream, { type: "ITEM", data: new Uint8Array([0xff]) });
    await until(() => wire.invalid === runs);
  }).run(RUN);
  expected({ errors: 1, invalid: 1 }, runs);
});

test("inbound/handlers/register", async ({ bench }) => {
  let registered = 0;
  await bench("inbound/handlers/register", () => {
    registered = new Handlers()
      .serverStream(FEED, () => [])
      .clientStream(UPLOAD, () => 0)
      .bidiStream(TALK, () => []).size;
  }).run(RUN);
  if (registered !== 3) throw new Error(`${registered} methods registered, not 3`);
});
