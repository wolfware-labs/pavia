import { runInNewContext } from "node:vm";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  CloseCode,
  ConnectError,
  type ConnectOptions,
  connect,
  type Ending,
  encodeData,
  type Frame,
  Handlers,
  type NotifySignature,
  type ServerStreamSignature,
  StatusCode,
  type StatusError,
} from "../src/index.js";
import { established, establishedStreaming, FakeSocket, options, socket } from "./fake-socket.js";
import { CONTRACT, concat, encodeError, failure, framesOnStreams, HB, IDLE, message, welcome } from "./support.js";

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

const PING: CallSignature = { method: "ping", params: [], returns: "unit", types: {} };
const BYE: NotifySignature = { method: "chat/bye", params: [], types: {} };

describe("connect", () => {
  it("requests pavia.1, sends HELLO on open and resolves on WELCOME", async () => {
    const { connection, ws } = await established({ codecs: ["json"] }, { codec: "json" });
    expect(ws.url).toBe("wss://example.test/rt");
    expect(ws.protocols).toBe("pavia.1");
    expect(ws.binaryType).toBe("arraybuffer");
    expect(ws.sent[0]).toMatchObject({ type: "HELLO", codecs: ["json"] });
    expect(connection.welcome.session).toBe("s1");
  });

  it("reads a message whose ArrayBuffer was made in another realm", async () => {
    const pending = connect("wss://example.test/rt", options());
    const ws = socket();
    ws.open();
    const bytes = message(welcome());
    const foreign = runInNewContext(`new ArrayBuffer(${bytes.length})`) as ArrayBuffer;
    expect(foreign instanceof ArrayBuffer).toBe(false);
    new Uint8Array(foreign).set(bytes);
    ws.onmessage?.({ data: foreign });
    expect((await pending).welcome.session).toBe("s1");
  });

  it("fails before opening a socket when the options make a HELLO no server accepts", () => {
    expect(encodeError(() => connect("wss://example.test/rt", options({ limits: { maxFrame: 32_768n } }))).kind).toBe(
      "limits_below_floor",
    );
    expect(FakeSocket.count).toBe(0);
  });

  it("rejects on REJECT, on CLOSE before WELCOME and on the handshake timeout", async () => {
    const rejected = connect("wss://example.test/rt", options());
    socket().open();
    socket().receive({ type: "REJECT", code: BigInt(CloseCode.FORBIDDEN), msg: "no" });
    const ending = { kind: "rejected", code: CloseCode.FORBIDDEN, msg: "no" };
    await expect(rejected).rejects.toMatchObject({ ending });

    const closed = connect("wss://example.test/rt", options());
    socket().open();
    socket().drop(1006);
    await expect(closed).rejects.toBeInstanceOf(ConnectError);

    const slow = connect("wss://example.test/rt", options({ handshakeTimeout: 1_000 }));
    socket().open();
    const ws = socket();
    vi.advanceTimersByTime(1_000);
    await expect(slow).rejects.toMatchObject({ ending: { code: CloseCode.HANDSHAKE_TIMEOUT } });
    expect(ws.closedWith?.code).toBe(4000 + CloseCode.HANDSHAKE_TIMEOUT);
  });

  it("treats a WebSocket error as a lost transport, before WELCOME and after it", async () => {
    const pending = connect("wss://example.test/rt", options());
    socket().open();
    socket().onerror?.({});
    await expect(pending).rejects.toMatchObject({ ending: { kind: "transport_lost" } });
    const { connection, ws } = await established();
    ws.onerror?.({});
    ws.drop(1006);
    expect(connection.closedWith).toEqual({ kind: "transport_lost" });
  });

  it("closes with PROTOCOL_ERROR when the server does not select pavia.1", async () => {
    const pending = connect("wss://example.test/rt", options());
    const ws = socket();
    ws.open("");
    await expect(pending).rejects.toMatchObject({ ending: { code: CloseCode.PROTOCOL_ERROR } });
    expect(ws.closedWith?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    expect(ws.sent).toEqual([]);
  });

  it("warns once and dispatches contractMismatch after connect resolves", async () => {
    const warn = vi.fn();
    const remote = new Uint8Array(32).fill(9);
    const { connection } = await established({ contract: CONTRACT, warn }, { contract: remote });
    const seen = vi.fn();
    connection.addEventListener("contractMismatch", seen);
    vi.advanceTimersByTime(0);
    expect(seen).toHaveBeenCalledTimes(1);
    expect((seen.mock.calls[0]?.[0] as CustomEvent).detail).toEqual({ local: CONTRACT, remote });
    expect(warn).toHaveBeenCalledTimes(1);
    expect(warn.mock.calls[0]?.[0]).toContain("07".repeat(32));
    expect(connection.contractMismatch).toEqual({ local: CONTRACT, remote });
    expect(connection.closedWith).toBeUndefined();
  });

  it("does not warn when the fingerprints match or the server sends none", async () => {
    for (const fields of [{ contract: CONTRACT }, {}]) {
      const warn = vi.fn();
      const { connection } = await established({ contract: CONTRACT, warn }, fields);
      const seen = vi.fn();
      connection.addEventListener("contractMismatch", seen);
      vi.advanceTimersByTime(0);
      expect([seen.mock.calls.length, warn.mock.calls.length]).toEqual([0, 0]);
    }
  });
});

describe("the capabilities HELLO requests for client methods", () => {
  const ECHO: CallSignature = { method: "chat/echo", params: [], returns: "unit", types: {} };
  const FEED: ServerStreamSignature = { method: "chat/feed", params: [], yields: "u32", types: {} };

  function handlersOf(kind: "call" | "serverStream"): Handlers {
    const handlers = new Handlers();
    return kind === "call" ? handlers.call(ECHO, () => undefined) : handlers.serverStream(FEED, () => []);
  }

  async function requested(extra: Partial<ConnectOptions>): Promise<readonly string[] | undefined> {
    const { ws } = await established(extra);
    return (ws.sent[0] as Extract<Frame, { type: "HELLO" }>).caps;
  }

  it("asks for server-calls with any handler, and for streams only with a streaming one", async () => {
    expect(await requested({ handlers: handlersOf("call") })).toEqual(["server-calls"]);
    expect(await requested({ handlers: handlersOf("serverStream") })).toEqual(["server-calls", "streams"]);
  });

  it("asks for each once when the application already listed it", async () => {
    const caps = ["streams", "calls", "server-calls"];
    expect(await requested({ handlers: handlersOf("serverStream"), caps })).toEqual(caps);
    expect(await requested({ handlers: handlersOf("call"), caps: ["streams"] })).toEqual(["streams", "server-calls"]);
  });

  it("asks for neither without handlers", async () => {
    expect(await requested({})).toBeUndefined();
    expect(await requested({ handlers: new Handlers() })).toBeUndefined();
  });
});

describe("connection", () => {
  it("holds events from the WELCOME message until connect has resolved", async () => {
    const pending = connect("wss://example.test/rt", options({ contract: CONTRACT }));
    const ws = socket();
    ws.open();
    const both = new Uint8Array([
      ...message(welcome({ contract: new Uint8Array(32).fill(9) })),
      ...message({ type: "GOAWAY", code: 7n, msg: "bye" }),
      ...message({ type: "CLOSE", code: 0n }),
    ]);
    ws.onmessage?.({ data: both.buffer });
    const connection = await pending;
    const seen: string[] = [];
    for (const type of ["contractMismatch", "frame", "close"]) connection.addEventListener(type, () => seen.push(type));
    vi.advanceTimersByTime(0);
    expect(seen).toEqual(["contractMismatch", "frame", "close"]);
  });

  it("resolves when the WELCOME message goes on with a frame that closes the session", async () => {
    const pending = connect("wss://example.test/rt", options({ contract: CONTRACT }));
    const ws = socket();
    ws.open();
    const data = concat([message(welcome({ contract: new Uint8Array(32).fill(9) })), message({ type: "END" }, 0)]);
    ws.onmessage?.({ data: data.buffer });
    const connection = await pending;
    const seen: string[] = [];
    for (const type of ["contractMismatch", "close"]) connection.addEventListener(type, () => seen.push(type));
    vi.advanceTimersByTime(0);
    expect(seen).toEqual(["contractMismatch", "close"]);
    expect(connection.closedWith).toMatchObject({ kind: "closed", by: "local", code: CloseCode.PROTOCOL_ERROR });
    expect(ws.closedWith?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("hands on no held frame after a listener closes the session", async () => {
    const pending = connect("wss://example.test/rt", options());
    const ws = socket();
    ws.open();
    const goaway = (msg: string) => message({ type: "GOAWAY", code: 7n, msg });
    const data = concat([message(welcome()), goaway("one"), goaway("two")]);
    ws.onmessage?.({ data: data.buffer });
    const connection = await pending;
    const seen: string[] = [];
    connection.addEventListener("frame", (event) => {
      const { frame } = (event as CustomEvent<{ frame: { msg: string } }>).detail;
      seen.push(`frame ${frame.msg}`);
      void connection.close();
    });
    connection.addEventListener("close", () => seen.push("close"));
    vi.advanceTimersByTime(0);
    expect(seen).toEqual(["frame one", "close"]);
  });

  it("ends the session and hands on no later frame when a frame listener closes it", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const seen: string[] = [];
    connection.addEventListener("frame", (event) => {
      seen.push(`frame ${(event as CustomEvent<{ frame: { msg: string } }>).detail.frame.msg}`);
      void connection.close(CloseCode.GOING_AWAY);
    });
    connection.addEventListener("close", () => seen.push("close"));
    const goaway = (msg: string) => message({ type: "GOAWAY", code: 7n, msg });
    ws.onmessage?.({ data: concat([goaway("one"), goaway("two")]).buffer });
    expect(seen).toEqual(["frame one", "close"]);
    expect(connection.closedWith).toMatchObject({ kind: "closed", code: CloseCode.GOING_AWAY, by: "local" });
    expect([ws.sent.at(-1), ws.closedWith?.code]).toEqual([
      { type: "CLOSE", code: BigInt(CloseCode.GOING_AWAY) },
      4000 + CloseCode.GOING_AWAY,
    ]);
  });

  it("sends a CALL a frame listener makes and goes on to the next frame", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const seen: string[] = [];
    connection.addEventListener("frame", (event) => {
      const { msg } = (event as CustomEvent<{ frame: { msg: string } }>).detail.frame;
      seen.push(`frame ${msg}`);
      if (msg === "one") void connection.call(PING, []).catch(() => {});
    });
    const goaway = (msg: string) => message({ type: "GOAWAY", code: 7n, msg });
    ws.onmessage?.({ data: concat([goaway("one"), goaway("two")]).buffer });
    expect(seen).toEqual(["frame one", "frame two"]);
    expect(ws.sentOn.at(-1)).toMatchObject({ stream: 2, frame: { type: "CALL", method: "ping" } });
    expect(connection.closedWith).toBeUndefined();
  });

  it("drops the NOTIFY a frame listener makes before the CLOSE it asks for next", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    connection.addEventListener("frame", () => {
      connection.notify(BYE, []);
      void connection.close(CloseCode.GOING_AWAY);
    });
    const sent = ws.sentOn.length;
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
  });

  it("drops the CALL a frame listener makes before the CLOSE it asks for next, and rejects it with nx", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const left = failure(connection.call(PING, []));
    let outcome: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      outcome = failure(connection.call(PING, []));
      void connection.close(CloseCode.GOING_AWAY);
    });
    const sent = ws.sentOn.length;
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
    const unsent = { code: StatusCode.UNAVAILABLE, nx: true, message: "the session ended before the CALL was sent" };
    expect(await outcome).toMatchObject(unsent);
    expect(await left).toMatchObject({ code: StatusCode.UNAVAILABLE, nx: false, message: "the session ended" });
  });

  it("drops a CALL a frame listener makes and aborts before it closes, and rejects it with nx", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    let outcome: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      const controller = new AbortController();
      outcome = failure(connection.call(PING, [], { signal: controller.signal }));
      controller.abort();
      void connection.close(CloseCode.GOING_AWAY);
    });
    const sent = ws.sentOn.length;
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
    expect(await outcome).toMatchObject({ code: StatusCode.CANCELLED, nx: true });
  });

  it("drops a CALL a frame listener makes and closes before it aborts, and rejects it with nx", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    let outcome: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      const controller = new AbortController();
      outcome = failure(connection.call(PING, [], { signal: controller.signal }));
      void connection.close(CloseCode.GOING_AWAY);
      controller.abort();
    });
    const sent = ws.sentOn.length;
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
    expect(await outcome).toMatchObject({ code: StatusCode.CANCELLED, nx: true });
  });

  it("resolves a call whose RESULT the socket delivers inside the send of its CALL", async () => {
    class Answering extends FakeSocket {
      override send(data: Uint8Array): void {
        super.send(data);
        const call = framesOnStreams(data).find(({ frame }) => frame.type === "CALL");
        if (call === undefined) return;
        this.receive({ type: "RESULT", data: encodeData("unit", {}, null, "cbor") }, call.stream);
      }
    }
    const { connection, ws } = await established({ WebSocket: Answering });
    vi.advanceTimersByTime(0);
    await expect(connection.call(PING, [])).resolves.toBeNull();
    expect(ws.sentOn.at(-1)).toMatchObject({ stream: 2, frame: { type: "CALL", method: "ping" } });
  });

  it("resolves a call whose options getter sends a NOTIFY", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const options = {
      get signal() {
        connection.notify(BYE, []);
        return undefined;
      },
    };
    const pending = connection.call(PING, [], options);
    expect(ws.sentOn.at(-1)).toMatchObject({ stream: 2, frame: { type: "CALL", method: "ping" } });
    ws.receive({ type: "RESULT", data: encodeData("unit", {}, null, "cbor") }, 2);
    await expect(pending).resolves.toBeNull();
  });

  it("rejects with nx a call whose options getter closes the connection", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const options = {
      get signal() {
        void connection.close();
        return undefined;
      },
    };
    const outcome = failure(connection.call(PING, [], options));
    expect(ws.sentOn.filter(({ stream }) => stream === 2)).toEqual([]);
    expect(await outcome).toMatchObject({ code: StatusCode.UNAVAILABLE, nx: true });
  });

  it("rejects with UNAVAILABLE nx a call whose metadata getter closes the connection", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const meta = {
      get trace() {
        void connection.close();
        return "t1";
      },
    };
    const outcome = failure(connection.call(PING, [], { meta }));
    expect(ws.sentOn.filter(({ stream }) => stream === 2)).toEqual([]);
    expect(await outcome).toMatchObject({ code: StatusCode.UNAVAILABLE, nx: true });
  });

  it("rejects with UNAVAILABLE nx a call whose argument getter closes the connection", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const MOVE: CallSignature = {
      method: "move",
      params: [{ ref: "Point" }],
      returns: "unit",
      types: { Point: { struct: { fields: [{ name: "x", type: "u32" }] } } },
    };
    const point = {
      get x() {
        void connection.close();
        return 1;
      },
    };
    const outcome = failure(connection.call(MOVE, [point]));
    expect(ws.sentOn.filter(({ stream }) => stream === 2)).toEqual([]);
    expect(await outcome).toMatchObject({ code: StatusCode.UNAVAILABLE, nx: true });
  });

  it("withdraws unsent, CANCELLED nx, a call whose metadata getter aborts its signal", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const controller = new AbortController();
    const meta = {
      get trace() {
        controller.abort();
        return "t1";
      },
    };
    const outcome = failure(connection.call(PING, [], { signal: controller.signal, meta }));
    expect(ws.sentOn.filter(({ stream }) => stream === 2)).toEqual([]);
    expect(await outcome).toMatchObject({ code: StatusCode.CANCELLED, nx: true });
    expect(connection.closedWith).toBeUndefined();
  });

  it("closes with PROTOCOL_ERROR for a RESULT on the stream of the only CALL, withdrawn unsent (6.1)", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const abort = () => {
      const controller = new AbortController();
      void connection.call(PING, [], { signal: controller.signal }).catch(() => {});
      controller.abort();
    };
    connection.addEventListener("frame", abort, { once: true });
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    const sent = ws.sentOn.length;
    ws.receive({ type: "RESULT", data: encodeData("unit", {}, null, "cbor") }, 2);
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
    expect(connection.closedWith).toMatchObject({ kind: "closed", by: "local", code: CloseCode.PROTOCOL_ERROR });
  });

  it("closes with PROTOCOL_ERROR for a RESULT on a stream above the highest opened when it arrived (6.1)", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    connection.addEventListener("frame", () => void connection.call(PING, []).catch(() => {}));
    const sent = ws.sentOn.length;
    const answer = message({ type: "RESULT", data: encodeData("unit", {}, null, "cbor") }, 2);
    ws.onmessage?.({ data: concat([message({ type: "GOAWAY", code: 7n, msg: "one" }), answer]).buffer });
    expect(ws.sent.slice(sent).map((frame) => frame.type)).toEqual(["CLOSE"]);
    expect(connection.closedWith).toMatchObject({ kind: "closed", by: "local", code: CloseCode.PROTOCOL_ERROR });
  });

  it("drops a CALL a frame listener makes and aborts, freeing its max_calls place, with nx", async () => {
    const { connection, ws } = await established({}, { limits: { ...welcome().limits, maxCalls: 1n } });
    vi.advanceTimersByTime(0);
    let outcome: Promise<StatusError> | undefined;
    connection.addEventListener("frame", () => {
      const controller = new AbortController();
      outcome = failure(connection.call(PING, [], { signal: controller.signal }));
      controller.abort();
    });
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(await outcome).toMatchObject({ code: StatusCode.CANCELLED, nx: true });
    expect(ws.sentOn.filter(({ stream }) => stream === 2)).toEqual([]);
    expect(connection.closedWith).toBeUndefined();
    void connection.call(PING, []).catch(() => {});
    expect(ws.sentOn.at(-1)).toMatchObject({ stream: 2, frame: { type: "CALL", method: "ping" } });
  });

  it("sends CANCEL for a CALL that left before a frame listener aborts it, and rejects it without nx", async () => {
    const { connection, ws } = await established();
    vi.advanceTimersByTime(0);
    const controller = new AbortController();
    const outcome = failure(connection.call(PING, [], { signal: controller.signal }));
    connection.addEventListener("frame", () => controller.abort());
    ws.onmessage?.({ data: message({ type: "GOAWAY", code: 7n, msg: "one" }).buffer });
    expect(ws.sentOn.filter(({ stream }) => stream === 2).map(({ frame }) => frame.type)).toEqual(["CALL", "CANCEL"]);
    expect(await outcome).toMatchObject({ code: StatusCode.CANCELLED, nx: false });
  });

  it("finishes the handshake when the warn callback throws", async () => {
    const warn = () => {
      throw new Error("boom");
    };
    const { connection } = await established({ contract: CONTRACT, warn }, { contract: new Uint8Array(32).fill(9) });
    expect(connection.contractMismatch).toBeDefined();
  });

  it("keeps timer delays within what setTimeout holds", async () => {
    const spy = vi.spyOn(globalThis, "setTimeout");
    await established({}, { hb: 2n ** 40n, idle: 2n ** 40n });
    const delays = spy.mock.calls.map((call) => call[1] as number);
    expect(Math.max(...delays)).toBeLessThanOrEqual(2 ** 31 - 1);
    spy.mockRestore();
  });


  it("pings after hb, answers PING and closes with IDLE_TIMEOUT when the server goes quiet", async () => {
    const { connection, ws } = await established();
    const ended = vi.fn();
    connection.addEventListener("close", ended);
    ws.receive({ type: "PING", data: Uint8Array.of(5) });
    expect(ws.sent.at(-1)).toEqual({ type: "PONG", data: Uint8Array.of(5) });
    vi.advanceTimersByTime(HB);
    expect(ws.sent.at(-1)).toEqual({ type: "PING", data: new Uint8Array(0) });
    vi.advanceTimersByTime(IDLE - HB);
    expect(ws.closedWith).toEqual({ code: 4000 + CloseCode.IDLE_TIMEOUT, reason: "" });
    expect((ended.mock.calls[0]?.[0] as CustomEvent<Ending>).detail).toEqual({
      kind: "closed",
      code: CloseCode.IDLE_TIMEOUT,
      by: "local",
    });
  });

  it("closes with CLOSE and 4000 + code and resolves with the ending", async () => {
    const { connection, ws } = await established();
    const ending = await connection.close(CloseCode.GOING_AWAY, "deploy");
    expect(ws.sent.at(-1)).toEqual({ type: "CLOSE", code: BigInt(CloseCode.GOING_AWAY), msg: "deploy" });
    expect(ws.closedWith).toEqual({ code: 4000 + CloseCode.GOING_AWAY, reason: "deploy" });
    expect(ending).toEqual({ kind: "closed", code: CloseCode.GOING_AWAY, msg: "deploy", by: "local" });
    expect(connection.closedWith).toEqual(ending);
    expect(connection.welcome.session).toBe("s1");
  });

  it("sends no PONG for a PING in the message that carries the server's CLOSE (spec 4.1)", async () => {
    const { connection, ws } = await established();
    const before = ws.sent.length;
    const data = concat([message({ type: "PING", data: Uint8Array.of(5) }), message({ type: "CLOSE", code: 0n })]);
    ws.onmessage?.({ data: data.buffer });
    expect(ws.sent.slice(before)).toEqual([]);
    expect(connection.closedWith).toMatchObject({ kind: "closed", by: "peer" });
  });

  it("ends when the server closes, mapping an unknown code to INTERNAL", async () => {
    const { connection, ws } = await established();
    ws.receive({ type: "CLOSE", code: 77n });
    expect(connection.closedWith).toEqual({ kind: "closed", code: CloseCode.INTERNAL, by: "peer" });
    expect(ws.closedWith?.code).toBe(4000 + CloseCode.INTERNAL);
  });

  it("passes frames of the control stream on as frame events", async () => {
    const { connection, ws } = await established();
    const frames = vi.fn();
    connection.addEventListener("frame", frames);
    vi.advanceTimersByTime(0);
    const goaway = { type: "GOAWAY", code: 7n, msg: "bye" } as const;
    ws.receive(goaway, 0);
    expect(frames.mock.calls.map(([event]) => (event as CustomEvent).detail)).toEqual([{ stream: 0, frame: goaway }]);
  });

  it("ends with PROTOCOL_ERROR on a text message", async () => {
    const { connection, ws } = await established();
    ws.onmessage?.({ data: "text" });
    expect(connection.closedWith).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
  });
});

describe("the hold while the socket's buffer is full (spec 4.3)", () => {
  const HIGH_WATER = 1_048_576;
  const UPLOAD: ClientStreamSignature = {
    method: "peer/upload",
    params: [],
    accepts: "u32",
    returns: "u32",
    types: {},
  };
  const CHAT: BidiStreamSignature = { method: "peer/chat", params: [], accepts: "u32", yields: "u32", types: {} };
  const COUNT: ServerStreamSignature = { method: "peer/count", params: [], yields: "u32", types: {} };

  interface Feeder {
    readonly items: AsyncIterable<number>;
    push(value: number): void;
    end(): void;
  }

  function feeder(): Feeder {
    const waiting: ((result: IteratorResult<number>) => void)[] = [];
    const ready: IteratorResult<number>[] = [];
    const deliver = (result: IteratorResult<number>) => {
      const next = waiting.shift();
      if (next === undefined) ready.push(result);
      else next(result);
    };
    return {
      items: {
        [Symbol.asyncIterator]: () => ({
          next: () => {
            const result = ready.shift();
            return result === undefined
              ? new Promise<IteratorResult<number>>((resolve) => waiting.push(resolve))
              : Promise.resolve(result);
          },
        }),
      },
      push: (value) => deliver({ done: false, value }),
      end: () => deliver({ done: true, value: undefined }),
    };
  }

  const item: Frame = { type: "ITEM", data: encodeData("u32", {}, 1, "cbor") };

  function written(ws: FakeSocket): string[] {
    return ws.sentOn.filter(({ stream }) => stream !== 0).map(({ stream, frame }) => `${stream} ${frame.type}`);
  }

  const flush = () => vi.advanceTimersByTimeAsync(0);

  it("holds a client stream's ITEM but writes a server stream's CANCEL", async () => {
    const { connection, ws } = await establishedStreaming();
    const feed = feeder();
    connection.clientStream(UPLOAD, [], feed.items).catch(() => {});
    const reader = connection.serverStream(COUNT, [])[Symbol.asyncIterator]();
    reader.next().catch(() => {});
    await flush();
    ws.bufferedAmount = HIGH_WATER;
    feed.push(1);
    await flush();
    expect(written(ws)).toEqual(["2 CALL", "4 CALL"]);
    await reader.return?.();
    expect(written(ws)).toEqual(["2 CALL", "4 CALL", "4 CANCEL"]);
  });

  it("writes a CREDIT on a bidi stream whose own ITEM is held, and one on another stream", async () => {
    const { connection, ws } = await establishedStreaming();
    const feed = feeder();
    const chat = connection.bidiStream<number>(CHAT, [], feed.items)[Symbol.asyncIterator]();
    const first = chat.next();
    const counting = connection.serverStream<number>(COUNT, [])[Symbol.asyncIterator]();
    const second = counting.next();
    await flush();
    ws.bufferedAmount = HIGH_WATER;
    feed.push(1);
    await flush();
    ws.receive(item, 2);
    ws.receive(item, 4);
    await Promise.all([first, second]);
    expect(written(ws)).toEqual(["2 CALL", "4 CALL", "2 CREDIT", "4 CREDIT"]);
    ws.bufferedAmount = 0;
    await vi.advanceTimersByTimeAsync(16);
    expect(written(ws).at(-1)).toBe("2 ITEM");
  });

  it("writes a client stream's END, queued once its last ITEM left, while the hold is on", async () => {
    const { connection, ws } = await establishedStreaming();
    const feed = feeder();
    connection.clientStream(UPLOAD, [], feed.items).catch(() => {});
    await flush();
    feed.push(1);
    await flush();
    expect(written(ws)).toEqual(["2 CALL", "2 ITEM"]);
    ws.bufferedAmount = HIGH_WATER;
    feed.end();
    await flush();
    expect(written(ws)).toEqual(["2 CALL", "2 ITEM", "2 END"]);
  });

  it("lets a held ITEM out at the next re-read once the buffer falls, not at once", async () => {
    const { connection, ws } = await establishedStreaming();
    const feed = feeder();
    connection.clientStream(UPLOAD, [], feed.items).catch(() => {});
    await flush();
    ws.bufferedAmount = HIGH_WATER;
    feed.push(1);
    await flush();
    await vi.advanceTimersByTimeAsync(100);
    expect(written(ws)).toEqual(["2 CALL"]);
    ws.bufferedAmount = HIGH_WATER - 1;
    await flush();
    expect(written(ws)).toEqual(["2 CALL"]);
    await vi.advanceTimersByTimeAsync(16);
    expect(written(ws)).toEqual(["2 CALL", "2 ITEM"]);
  });

  it("re-reads bufferedAmount every 16 ms only while frames wait", async () => {
    const { connection, ws } = await establishedStreaming();
    let reads = 0;
    let level = 0;
    Object.defineProperty(ws, "bufferedAmount", {
      get: () => {
        reads++;
        return level;
      },
      set: (value: number) => {
        level = value;
      },
    });
    const feed = feeder();
    connection.clientStream(UPLOAD, [], feed.items).catch(() => {});
    await flush();
    level = HIGH_WATER;
    ws.receive({ type: "PING", data: new Uint8Array() });
    await flush();
    const idle = reads;
    await vi.advanceTimersByTimeAsync(1000);
    expect(reads).toBe(idle);
    feed.push(1);
    await flush();
    const held = reads;
    await vi.advanceTimersByTimeAsync(160);
    expect(reads - held).toBeGreaterThanOrEqual(10);
  });
});

describe("the starting credit", () => {
  it("hands the session's starting credit, from HELLO window and max_frame, to the call and callee hosts", async () => {
    const { connection } = await established({ limits: { window: 70_000n, maxFrame: 65_536n } });
    const hosts = connection as unknown as {
      readonly calls: { readonly host: { readonly startingCredit: number } };
      readonly inbound: { readonly host: { readonly startingCredit: number } };
    };
    expect([hosts.calls.host.startingCredit, hosts.inbound.host.startingCredit]).toEqual([70_000, 70_000]);
    connection.close();
  });
});
