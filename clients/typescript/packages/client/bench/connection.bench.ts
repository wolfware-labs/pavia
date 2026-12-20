/**
 * Benchmarks of server calls and notifications received through {@link connect} (spec 8.8, 9.1),
 * run with `pnpm run bench`: a WebSocket message with a server CALL, from the socket's `onmessage`
 * to the RESULT sent back, and one with a NOTIFY, to its handler's run. They cover the driver's
 * path around the inbound dispatcher: routing by stream, deferring the handler, and arming the
 * timer. The socket is in memory, and each CALL message is encoded inside the timed run, since
 * every call needs a stream ID above the last. `connection/release/burst` connects with a WELCOME
 * message that also carries 5000 GOAWAY frames, held until {@link connect} resolves and then
 * dispatched as `frame` events. `connection/receive/refused-burst` sends one message of 1000 CALLs to
 * a method with no handler, to the last of the 1000 ERRORs sent back. `connection/call/unary` makes
 * an outgoing unary call, from {@link Connection.call} through its CALL sent to the RESULT
 * delivered on its stream and the promise settled. `connection/call/deadline` is the same call with
 * `deadline` set, so it also arms and clears the local deadline. `connection/notify` sends one
 * NOTIFY with an argument and metadata through {@link Connection.notify}, to the frame sent; it
 * checks after the run that every notification went out. `connection/call/cancelled` aborts
 * the call after its CALL left, so it sends CANCEL on the stream, and delivers the ERROR CANCELLED
 * that ends it. `connection/call/withdrawn` delivers a GOAWAY whose `frame` listener makes a call
 * and aborts it before its CALL leaves, so the CALL is taken back unsent.
 * `connection/end/calls` connects with a WELCOME whose `limits.max_calls` is 1000, makes 1000 calls
 * and closes the connection, to the last of the 1000 rejections. `connection/receive/lane-notify` is
 * `connection/receive/notify` on a server lane opened with LANE_OPEN once before the run, and checks
 * after it that the connection is still open.
 * `connection/stream/server` calls a server-stream method and reads its 100 items with `for await`,
 * delivered in one message encoded inside the run, with END sent once the last is read; each item
 * read grants its byte back with CREDIT, and the bench checks after the run that 100 CREDITs left
 * for each stream; the socket decodes what it is sent to count them, inside the run.
 * `connection/stream/server-typed` is the same stream through {@link mapFailures}, as the proxy of a
 * method with an error type reads it.
 * `connection/stream/callee` delivers a server CALL of shape 1 to a handler that yields 100 items, to
 * the END sent: each ITEM leaves through the socket, which reports it to the handler's call so the
 * next is pulled; it checks after the run that 100 ITEMs and one END were written for each call.
 * `connection/connect/stream-handlers` connects with a streaming handler registered, so HELLO adds
 * `server-calls` and `streams` itself, and checks after the run that HELLO listed each once.
 * `connection/stream/cancel` reads the first item of a server stream and leaves with `break`, to
 * the CANCEL sent, then delivers the ERROR CANCELLED that frees the stream.
 * `connection/stream/client` calls a client-stream method with 100 items and delivers the RESULT
 * once its END is written; it counts the frames the socket was given, inside the run, and checks after
 * it that 100 ITEMs and one END left for each run. `connection/stream/client-credit` sends 100 items of
 * 1000 bytes on a WELCOME whose window is 64 KiB, so the producer waits for CREDIT after the 65th
 * and the run delivers it; it checks that every item left and that the producer was held first.
 * `connection/stream/client-early` delivers an ERROR once the first ITEM is written, so the call
 * rejects and the producer's `return()` runs; it checks that `return()` ran for each run and that
 * no END or CANCEL left. `connection/stream/client-refused` sends 100 values, the first of which
 * does not encode, to a generator that catches the refusal thrown into it and goes on; it checks that
 * each run refused one value and sent the other 99. `connection/stream/bidi` reads 100 items from a
 * bidirectional stream while its producer sends 100; it checks the ITEMs, the CREDITs and the
 * END written. `connection/stream/bidi-break` delivers two items and the server's END of a
 * bidirectional stream in one message, on a WELCOME whose `max_calls` is 1, and the reader leaves
 * with `break` at the first item, before the END was read: each run sends one CANCEL, frees the
 * place for the next run and calls the producer's `return()`. `connection/send/backpressure` holds a client stream's ITEM with `bufferedAmount` above
 * 1 MiB while a server stream's reader takes an item and leaves, so its CREDIT and CANCEL are written;
 * a message then releases the ITEM and END once the buffer falls. It checks that nothing
 * but those two was written while the buffer was full and that the ITEM and END left after it.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import {
  connect,
  type Connection,
  StatusCode,
  StatusError,
  type WebSocketLike,
  type Welcome,
} from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  Handlers,
  mapFailures,
  type NotifySignature,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { encodeData, type Frame } from "../src/wire/index.js";
import { arrayBufferOf, concat, framesOnStreams, message, welcome } from "../test/support.js";
import { RUN } from "./options.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/systemNotice", params: ["string"], types: {} };

let sent: () => void = () => {};
let sink: ((data: Uint8Array) => void) | undefined;
let noticed: () => void = () => {};

class MemorySocket implements WebSocketLike {
  static last: MemorySocket | undefined;
  binaryType = "blob";
  protocol = "";
  bufferedAmount = 0;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { readonly data: unknown }) => void) | null = null;
  onclose: ((event: { readonly code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;

  constructor() {
    MemorySocket.last = this;
  }

  send(data: unknown): void {
    sent();
    sink?.(data as Uint8Array);
  }

  close(): void {}

  deliver(bytes: Uint8Array): void {
    this.onmessage?.({ data: arrayBufferOf(bytes) });
  }
}

const handlers = new Handlers()
  .call(CONFIRM, (args) => (args[0] as string).length > 0)
  .notify(NOTICE, (args) => {
    if ((args[0] as string).length > 0) noticed();
  });

async function established(
  caps: string[] = [],
  limits: Partial<Welcome["limits"]> = {},
  registry: Handlers = handlers,
): Promise<{ connection: Connection; socket: MemorySocket }> {
  const pending = connect("ws://bench.test/rt", { WebSocket: MemorySocket, handlers: registry, caps });
  const socket = MemorySocket.last as MemorySocket;
  socket.protocol = "pavia.1";
  socket.onopen?.({});
  const granted = { ...welcome().limits, ...limits };
  const hello = welcome({ caps: ["server-calls", ...caps], hb: 600_000n, idle: 6_000_000n, limits: granted });
  socket.deliver(message(hello));
  const connection = await pending;
  await new Promise((resolve) => setTimeout(resolve, 1));
  return { connection, socket };
}

const ARGS = encodeData({ tuple: ["string"] }, {}, ["Delete the room?"], "cbor");
const CALL: Frame = { type: "CALL", method: "chat/confirm", shape: 0n, data: ARGS };
const NOTIFY = message({ type: "NOTIFY", method: "chat/systemNotice", data: ARGS });

const HELD = 5_000;
const WELCOME_BURST = concat([
  message(welcome({ hb: 600_000n, idle: 6_000_000n })),
  ...Array.from({ length: HELD }, () => message({ type: "GOAWAY", code: 0n, msg: "" })),
]);

test("connection/release/burst", async ({ bench }) => {
  await bench("connection/release/burst", async () => {
    const pending = connect("ws://bench.test/rt", { WebSocket: MemorySocket });
    const socket = MemorySocket.last as MemorySocket;
    socket.protocol = "pavia.1";
    socket.onopen?.({});
    socket.deliver(WELCOME_BURST);
    const connection = await pending;
    let left = HELD;
    await new Promise<void>((resolve) => connection.addEventListener("frame", () => void (--left === 0 && resolve())));
    void connection.close();
  }).run(RUN);
});

test("connection/receive/call", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = -1;
  await bench("connection/receive/call", async () => {
    const done = new Promise<void>((resolve) => (sent = resolve));
    stream += 2;
    socket.deliver(message(CALL, stream));
    await done;
  }).run(RUN);
  void connection.close();
});

const RESULT: Frame = { type: "RESULT", data: encodeData("bool", {}, true, "cbor") };

test("connection/call/unary", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = 0;
  await bench("connection/call/unary", async () => {
    const pending = connection.call(CONFIRM, ["Delete the room?"]);
    stream += 2;
    socket.deliver(message(RESULT, stream));
    await pending;
  }).run(RUN);
  void connection.close();
});

test("connection/call/deadline", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = 0;
  await bench("connection/call/deadline", async () => {
    const pending = connection.call(CONFIRM, ["Delete the room?"], { deadline: 60_000 });
    stream += 2;
    socket.deliver(message(RESULT, stream));
    await pending;
  }).run(RUN);
  void connection.close();
});

const TYPING: NotifySignature = { method: "chat/typing", params: ["string"], types: {} };
const TYPING_META = { "x-room": "lobby" };

test("connection/notify", async ({ bench }) => {
  const { connection } = await established();
  let notified = 0;
  let out = 0;
  sent = () => void out++;
  await bench("connection/notify", () => {
    notified++;
    connection.notify(TYPING, ["Ada is typing"], { meta: TYPING_META });
  }).run(RUN);
  sent = () => {};
  if (notified === 0 || out !== notified) throw new Error(`${notified} notifications sent ${out} frames`);
  void connection.close();
});

const CANCELLED: Frame = { type: "ERROR", code: 1n, msg: "cancelled", data: new Uint8Array(0) };

let failed: unknown;

function fail(error: unknown): void {
  failed = error;
}

function failedWith(code: StatusCode, nx: boolean): void {
  if (!(failed instanceof StatusError) || failed.code !== code || failed.nx !== nx) {
    throw new Error(`the bench's calls did not fail with ${code}, nx ${nx}: ${String(failed)}`);
  }
}

test("connection/call/cancelled", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = 0;
  await bench("connection/call/cancelled", async () => {
    const controller = new AbortController();
    const pending = connection.call(CONFIRM, ["Delete the room?"], { signal: controller.signal }).catch(fail);
    stream += 2;
    controller.abort();
    socket.deliver(message(CANCELLED, stream));
    await pending;
  }).run(RUN);
  failedWith(StatusCode.CANCELLED, false);
  void connection.close();
});

const GOAWAY = message({ type: "GOAWAY", code: 0n, msg: "" });

test("connection/call/withdrawn", async ({ bench }) => {
  const { connection, socket } = await established();
  let pending: Promise<unknown> = Promise.resolve();
  connection.addEventListener("frame", () => {
    const controller = new AbortController();
    pending = connection.call(CONFIRM, ["Delete the room?"], { signal: controller.signal }).catch(fail);
    controller.abort();
  });
  await bench("connection/call/withdrawn", async () => {
    socket.deliver(GOAWAY);
    await pending;
  }).run(RUN);
  failedWith(StatusCode.CANCELLED, true);
  void connection.close();
});

const IN_FLIGHT = 1_000;
const WELCOME_MAX_CALLS = message(
  welcome({ hb: 600_000n, idle: 6_000_000n, limits: { ...welcome().limits, maxCalls: BigInt(IN_FLIGHT) } }),
);

test("connection/end/calls", async ({ bench }) => {
  await bench("connection/end/calls", async () => {
    const connecting = connect("ws://bench.test/rt", { WebSocket: MemorySocket });
    const socket = MemorySocket.last as MemorySocket;
    socket.protocol = "pavia.1";
    socket.onopen?.({});
    socket.deliver(WELCOME_MAX_CALLS);
    const connection = await connecting;
    const calls = Array.from({ length: IN_FLIGHT }, () => connection.call(CONFIRM, ["Delete the room?"]).catch(fail));
    void connection.close();
    await Promise.all(calls);
  }).run(RUN);
  failedWith(StatusCode.UNAVAILABLE, false);
});

const REFUSED = 1_000;
const MISSING: Frame = { ...CALL, method: "chat/missing" };

test("connection/receive/refused-burst", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = -1;
  await bench("connection/receive/refused-burst", async () => {
    let left = REFUSED;
    const done = new Promise<void>((resolve) => (sent = () => void (--left === 0 && resolve())));
    const burst = Array.from({ length: REFUSED }, () => message(MISSING, (stream += 2)));
    socket.deliver(concat(burst));
    await done;
  }).run(RUN);
  void connection.close();
});

test("connection/receive/notify", async ({ bench }) => {
  const { connection, socket } = await established();
  await bench("connection/receive/notify", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    socket.deliver(NOTIFY);
    await done;
  }).run(RUN);
  void connection.close();
});

test("connection/receive/lane-notify", async ({ bench }) => {
  const { connection, socket } = await established(["lanes"]);
  socket.deliver(message({ type: "LANE_OPEN", lane: 1n }, 1));
  const onLane = message({ type: "NOTIFY", method: "chat/systemNotice", data: ARGS }, 1);
  await bench("connection/receive/lane-notify", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    socket.deliver(onLane);
    await done;
  }).run(RUN);
  if (connection.closedWith !== undefined) throw new Error("the lane NOTIFY closed the connection");
  void connection.close();
});

const COUNT: ServerStreamSignature = { method: "peer/count", params: ["u32"], yields: "u32", types: {} };
const STREAMED = 100;
const ITEMS: Frame[] = Array.from({ length: STREAMED }, (_, n) => ({
  type: "ITEM",
  data: encodeData("u32", {}, n % 24, "cbor"),
}));
const FIRST: Frame = { type: "ITEM", data: encodeData("u32", {}, 1, "cbor") };

const readStreams = (name: string, open: (connection: Connection) => AsyncIterable<number>) =>
  test(name, async ({ bench }) => {
    const { connection, socket } = await established(["streams"]);
    let stream = 0;
    let runs = 0;
    let credits = 0;
    let sum = 0;
    sink = (data) => {
      for (const { frame } of framesOnStreams(data)) if (frame.type === "CREDIT") credits++;
    };
    await bench(name, async () => {
      stream += 2;
      runs++;
      let taken = 0;
      const items = open(connection);
      const reading = (async () => {
        for await (const value of items) {
          sum += value;
          if (++taken === STREAMED) socket.deliver(message({ type: "END" }, stream));
        }
      })();
      socket.deliver(concat(ITEMS.map((item) => message(item, stream))));
      await reading;
    }).run(RUN);
    sink = undefined;
    if (credits !== runs * STREAMED) throw new Error(`${credits} CREDITs sent, not ${runs * STREAMED}`);
    const each = ITEMS.reduce((total, _, n) => total + (n % 24), 0);
    if (sum !== runs * each) throw new Error(`the items read add up to ${sum}, not ${runs * each}`);
    void connection.close();
  });

readStreams("connection/stream/server", (connection) => connection.serverStream<number>(COUNT, [STREAMED]));

readStreams("connection/stream/server-typed", (connection) =>
  mapFailures(connection.serverStream<number>(COUNT, [STREAMED]), (error) => error),
);

test("connection/stream/cancel", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  let stream = 0;
  let cancels = 0;
  let firsts = 0;
  let runs = 0;
  sink = (data) => {
    for (const { frame } of framesOnStreams(data)) if (frame.type === "CANCEL") cancels++;
  };
  await bench("connection/stream/cancel", async () => {
    stream += 2;
    runs++;
    const reading = (async () => {
      for await (const value of connection.serverStream<number>(COUNT, [STREAMED])) {
        firsts += value;
        break;
      }
    })();
    socket.deliver(message(FIRST, stream));
    await reading;
    socket.deliver(message(CANCELLED, stream));
  }).run(RUN);
  sink = undefined;
  if (cancels !== runs || firsts !== runs) throw new Error(`${cancels} CANCELs, ${firsts} first items, not ${runs}`);
  void connection.close();
});

const UPLOAD: ClientStreamSignature = { method: "peer/upload", params: [], accepts: "u32", returns: "u32", types: {} };
const BLOBS: ClientStreamSignature = { method: "peer/blobs", params: [], accepts: "bytes", returns: "u32", types: {} };
const CHAT: BidiStreamSignature = { method: "peer/chat", params: [], accepts: "u32", yields: "u32", types: {} };
const SENT = 100;
const NUMBERS = Array.from({ length: SENT }, (_, n) => n % 24);
const TOTAL: Frame = { type: "RESULT", data: encodeData("u32", {}, SENT, "cbor") };

const wire = { items: 0, ends: 0, credits: 0, cancels: 0 };
let wake: () => void = () => {};

function tally(data: Uint8Array): void {
  for (const { frame } of framesOnStreams(data)) {
    if (frame.type === "ITEM") wire.items++;
    else if (frame.type === "END") wire.ends++;
    else if (frame.type === "CREDIT") wire.credits++;
    else if (frame.type === "CANCEL") wire.cancels++;
  }
  wake();
}

async function until(done: () => boolean): Promise<void> {
  while (!done()) await new Promise<void>((resolve) => (wake = resolve));
}

function counting(): void {
  Object.assign(wire, { items: 0, ends: 0, credits: 0, cancels: 0 });
  sink = tally;
}

function wired(counts: Partial<typeof wire>, runs: number): void {
  sink = undefined;
  const wrong = Object.entries(counts).filter(([name, each]) => wire[name as keyof typeof wire] !== each * runs);
  if (runs === 0 || wrong.length !== 0) {
    throw new Error(`${runs} runs wrote ${JSON.stringify(wire)}, not ${JSON.stringify(counts)} each`);
  }
}

test("connection/stream/client", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  let stream = 0;
  let runs = 0;
  let answered = 0;
  counting();
  await bench("connection/stream/client", async () => {
    stream += 2;
    runs++;
    const pending = connection.clientStream<number>(UPLOAD, [], NUMBERS);
    await until(() => wire.ends === runs);
    socket.deliver(message(TOTAL, stream));
    answered += await pending;
  }).run(RUN);
  wired({ items: SENT, ends: 1 }, runs);
  if (answered !== runs * SENT) throw new Error(`the RESULTs add up to ${answered}, not ${runs * SENT}`);
  void connection.close();
});

const BLOB = new Uint8Array(1000);
const BLOB_LENGTH = encodeData("bytes", {}, BLOB, "cbor").length;
const TIGHT = { window: 65_536n, maxFrame: 65_536n };
const FITS = Math.floor(65_536 / BLOB_LENGTH);

test("connection/stream/client-credit", async ({ bench }) => {
  const { connection, socket } = await established(["streams"], TIGHT);
  const blobs = Array.from({ length: SENT }, () => BLOB);
  let stream = 0;
  let runs = 0;
  let held = 0;
  counting();
  await bench("connection/stream/client-credit", async () => {
    stream += 2;
    runs++;
    const pending = connection.clientStream<number>(BLOBS, [], blobs);
    await until(() => wire.items === (runs - 1) * SENT + FITS);
    await new Promise((resolve) => setTimeout(resolve, 0));
    if (wire.items === (runs - 1) * SENT + FITS) held++;
    socket.deliver(message({ type: "CREDIT", credit: BigInt(65_536) }, stream));
    await until(() => wire.items === runs * SENT);
    socket.deliver(message({ type: "CREDIT", credit: BigInt(65_536) }, stream));
    await until(() => wire.ends === runs);
    socket.deliver(message(TOTAL, stream));
    await pending;
  }).run(RUN);
  wired({ items: SENT, ends: 1 }, runs);
  if (held !== runs) throw new Error(`${held} of ${runs} runs held the producer after ${FITS} items`);
  void connection.close();
});

test("connection/stream/client-early", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  const refused: Frame = { type: "ERROR", code: 7n, msg: "no", data: new Uint8Array(0) };
  let stream = 0;
  let runs = 0;
  let returned = 0;
  let rejected = 0;
  counting();
  const endless = (): AsyncIterable<number> => ({
    [Symbol.asyncIterator]: () => ({
      next: () => Promise.resolve({ done: false, value: 1 }),
      return: () => {
        returned++;
        return Promise.resolve({ done: true, value: undefined });
      },
    }),
  });
  await bench("connection/stream/client-early", async () => {
    stream += 2;
    runs++;
    const pending = connection.clientStream<number>(UPLOAD, [], endless()).catch(() => void rejected++);
    await until(() => wire.items >= runs);
    socket.deliver(message(refused, stream));
    await pending;
  }).run(RUN);
  await new Promise((resolve) => setTimeout(resolve, 5));
  if (returned !== runs || rejected !== runs || wire.ends !== 0 || wire.cancels !== 0) {
    throw new Error(`${runs} runs: ${returned} return(), ${rejected} rejections, ${JSON.stringify(wire)}`);
  }
  sink = undefined;
  void connection.close();
});

test("connection/stream/client-refused", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  let stream = 0;
  let runs = 0;
  let refusals = 0;
  counting();
  async function* feed(): AsyncGenerator<unknown> {
    for (const [index, value] of NUMBERS.entries()) {
      try {
        yield index === 0 ? "not a number" : value;
      } catch {
        refusals++;
      }
    }
  }
  await bench("connection/stream/client-refused", async () => {
    stream += 2;
    runs++;
    const pending = connection.clientStream<number>(UPLOAD, [], feed());
    await until(() => wire.ends === runs);
    socket.deliver(message(TOTAL, stream));
    await pending;
  }).run(RUN);
  wired({ items: SENT - 1, ends: 1 }, runs);
  if (refusals !== runs) throw new Error(`${refusals} values refused in ${runs} runs`);
  void connection.close();
});

test("connection/stream/bidi", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  let stream = 0;
  let runs = 0;
  let sum = 0;
  counting();
  await bench("connection/stream/bidi", async () => {
    stream += 2;
    runs++;
    let taken = 0;
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [], NUMBERS)) {
        sum += value;
        if (++taken === SENT) socket.deliver(message({ type: "END" }, stream));
      }
    })();
    socket.deliver(concat(ITEMS.map((item) => message(item, stream))));
    await reading;
    await until(() => wire.ends === runs);
  }).run(RUN);
  wired({ items: SENT, ends: 1, credits: SENT }, runs);
  const each = NUMBERS.reduce((total, n) => total + n, 0);
  if (sum !== runs * each) throw new Error(`the items read add up to ${sum}, not ${runs * each}`);
  void connection.close();
});

test("connection/stream/bidi-break", async ({ bench }) => {
  const { connection, socket } = await established(["streams"], { maxCalls: 1n });
  let stream = 0;
  let runs = 0;
  let firsts = 0;
  let returned = 0;
  const silent: AsyncIterable<number> = {
    [Symbol.asyncIterator]: () => ({
      next: () => new Promise<IteratorResult<number>>(() => {}),
      return: () => {
        returned++;
        return Promise.resolve({ done: true, value: undefined });
      },
    }),
  };
  counting();
  await bench("connection/stream/bidi-break", async () => {
    stream += 2;
    runs++;
    const reading = (async () => {
      for await (const value of connection.bidiStream<number>(CHAT, [], silent)) {
        firsts += value;
        break;
      }
    })();
    socket.deliver(concat([message(FIRST, stream), message(FIRST, stream), message({ type: "END" }, stream)]));
    await reading;
  }).run(RUN);
  await new Promise((resolve) => setTimeout(resolve, 1));
  wired({ items: 0, ends: 0, credits: 1, cancels: 1 }, runs);
  if (firsts !== runs || returned !== runs) throw new Error(`${firsts} first items, ${returned} return(), not ${runs}`);
  void connection.close();
});

const FEED: ServerStreamSignature = { method: "peer/feed", params: [], yields: "u32", types: {} };
const FED = new Handlers().serverStream(FEED, () => NUMBERS);

test("connection/stream/callee", async ({ bench }) => {
  const { connection, socket } = await established(["streams"], {}, FED);
  const call: Frame = { type: "CALL", method: "peer/feed", shape: 1n, data: encodeData({ tuple: [] }, {}, [], "cbor") };
  let stream = -1;
  let runs = 0;
  counting();
  await bench("connection/stream/callee", async () => {
    stream += 2;
    runs++;
    socket.deliver(message(call, stream));
    await until(() => wire.ends === runs);
  }).run(RUN);
  wired({ items: SENT, ends: 1 }, runs);
  void connection.close();
});

test("connection/connect/stream-handlers", async ({ bench }) => {
  let hello: readonly string[] | undefined;
  sink = (data) => {
    for (const { frame } of framesOnStreams(data)) if (frame.type === "HELLO") hello = frame.caps;
  };
  await bench("connection/connect/stream-handlers", async () => {
    const { connection } = await established([], {}, FED);
    void connection.close();
  }).run(RUN);
  sink = undefined;
  const listed = (name: string) => hello?.filter((cap) => cap === name).length;
  if (listed("server-calls") !== 1 || listed("streams") !== 1) {
    throw new Error(`HELLO listed ${JSON.stringify(hello)}, not server-calls and streams once each`);
  }
});

const FULL = 2 * 1024 * 1024;

test("connection/send/backpressure", async ({ bench }) => {
  const { connection, socket } = await established(["streams"]);
  const lone = [7];
  let stream = 0;
  let runs = 0;
  let early = 0;
  let firsts = 0;
  counting();
  await bench("connection/send/backpressure", async () => {
    const uploading = stream + 2;
    const reading = stream + 4;
    stream += 4;
    runs++;
    const pending = connection.clientStream<number>(UPLOAD, [], lone);
    const leaving = (async () => {
      for await (const value of connection.serverStream<number>(COUNT, [STREAMED])) {
        firsts += value;
        break;
      }
    })();
    socket.bufferedAmount = FULL;
    socket.deliver(message(FIRST, reading));
    await leaving;
    await until(() => wire.cancels === runs && wire.credits === runs);
    early += wire.items + wire.ends - 2 * (runs - 1);
    socket.bufferedAmount = 0;
    socket.deliver(message(CANCELLED, reading));
    await until(() => wire.items === runs && wire.ends === runs);
    socket.deliver(message(TOTAL, uploading));
    await pending;
  }).run(RUN);
  if (early !== 0 || firsts !== runs) {
    throw new Error(`${early} frames written while full, ${firsts} first items in ${runs} runs`);
  }
  wired({ items: 1, ends: 1, credits: 1, cancels: 1 }, runs);
  void connection.close();
});
