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
 * `connection/stream/cancel` reads the first item of a server stream and leaves with `break`, to
 * the CANCEL sent, then delivers the ERROR CANCELLED that frees the stream.
 *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import {
  type CallSignature,
  connect,
  type Connection,
  encodeData,
  type Frame,
  Handlers,
  mapFailures,
  type NotifySignature,
  type ServerStreamSignature,
  StatusCode,
  StatusError,
  type WebSocketLike,
} from "../src/index.js";
import { arrayBufferOf, concat, framesOnStreams, message, welcome } from "../test/support.js";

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

async function established(caps: string[] = []): Promise<{ connection: Connection; socket: MemorySocket }> {
  const pending = connect("ws://bench.test/rt", { WebSocket: MemorySocket, handlers, caps });
  const socket = MemorySocket.last as MemorySocket;
  socket.protocol = "pavia.1";
  socket.onopen?.({});
  socket.deliver(message(welcome({ caps: ["server-calls", ...caps], hb: 600_000n, idle: 6_000_000n })));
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
  }).run();
});

test("connection/receive/call", async ({ bench }) => {
  const { connection, socket } = await established();
  let stream = -1;
  await bench("connection/receive/call", async () => {
    const done = new Promise<void>((resolve) => (sent = resolve));
    stream += 2;
    socket.deliver(message(CALL, stream));
    await done;
  }).run();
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
  }).run();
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
  }).run();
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
  }).run();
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
  }).run();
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
  }).run();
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
  }).run();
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
  }).run();
  void connection.close();
});

test("connection/receive/notify", async ({ bench }) => {
  const { connection, socket } = await established();
  await bench("connection/receive/notify", async () => {
    const done = new Promise<void>((resolve) => (noticed = resolve));
    socket.deliver(NOTIFY);
    await done;
  }).run();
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
  }).run();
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
    }).run();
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
  }).run();
  sink = undefined;
  if (cancels !== runs || firsts !== runs) throw new Error(`${cancels} CANCELs, ${firsts} first items, not ${runs}`);
  void connection.close();
});
