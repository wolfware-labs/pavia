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
 * `deadline` set, so it also arms and clears the local deadline.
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
  type NotifySignature,
  type WebSocketLike,
} from "../src/index.js";
import { arrayBufferOf, concat, message, welcome } from "../test/support.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/systemNotice", params: ["string"], types: {} };

let sent: () => void = () => {};
let noticed: () => void = () => {};

class MemorySocket implements WebSocketLike {
  static last: MemorySocket | undefined;
  binaryType = "blob";
  protocol = "";
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { readonly data: unknown }) => void) | null = null;
  onclose: ((event: { readonly code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;

  constructor() {
    MemorySocket.last = this;
  }

  send(): void {
    sent();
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

async function established(): Promise<{ connection: Connection; socket: MemorySocket }> {
  const pending = connect("ws://bench.test/rt", { WebSocket: MemorySocket, handlers });
  const socket = MemorySocket.last as MemorySocket;
  socket.protocol = "pavia.1";
  socket.onopen?.({});
  socket.deliver(message(welcome({ caps: ["server-calls"], hb: 600_000n, idle: 6_000_000n })));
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
