import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  type CallContext,
  type CallSignature,
  CloseCode,
  connect,
  type Connection,
  decodeData,
  encodeData,
  type Frame,
  Handlers,
  type BidiStreamSignature,
  type ServerStreamSignature,
  StatusCode,
  StatusError,
  type Welcome,
} from "../src/index.js";
import { type ChatHandlers, registerChatHandlers } from "./generated/contract.js";
import { establishedQuietly, FakeSocket, options, socket } from "./fake-socket.js";
import { CONTRACT, concat, EVERY_FRAME, message, welcome } from "./support.js";

const GRANTED = { caps: ["server-calls"] };
const LANES = { caps: ["server-calls", "lanes"] };
const CONFIRM_BACK: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const REAL_IMMEDIATE = setImmediate;

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

function confirmCall(prompt: string, extra: Partial<Extract<Frame, { type: "CALL" }>> = {}): Frame {
  const data = encodeData({ tuple: ["string"] }, {}, [prompt], "cbor");
  return { type: "CALL", method: "chat/confirm", shape: 0n, data, ...extra };
}

function notice(text: string): Frame {
  return { type: "NOTIFY", method: "chat/systemNotice", data: encodeData({ tuple: ["string"] }, {}, [text], "cbor") };
}

function app(overrides: Partial<ChatHandlers> = {}) {
  const log: string[] = [];
  const impl: ChatHandlers = {
    confirm: (prompt) => (log.push(`confirm ${prompt}`), prompt === "yes"),
    systemNotice: (text) => void log.push(`notice ${text}`),
    ...overrides,
  };
  return { log, handlers: registerChatHandlers(impl) };
}

function answers(ws: FakeSocket, stream: number): Frame[] {
  return ws.sentOn.filter((sent) => sent.stream === stream).map(({ frame }) => frame);
}

describe("client methods in the generated form", () => {
  it("register every client method of the service", () => {
    const { handlers } = app();
    expect(handlers.size).toBe(2);
  });

  it("type each handler's parameters from the contract", () => {
    type Fits<F, T> = F extends T ? true : false;
    const numberPrompt: Fits<(prompt: number) => boolean, ChatHandlers["confirm"]> = false;
    const stringPrompt: Fits<(prompt: string) => boolean, ChatHandlers["confirm"]> = true;
    const missing: Fits<Omit<ChatHandlers, "systemNotice">, ChatHandlers> = false;
    expect([numberPrompt, stringPrompt, missing]).toEqual([false, true, false]);
  });
});

describe("server calls over a connection", () => {
  it("request server-calls in HELLO only with a registered handler, and only once", async () => {
    const requested: (readonly string[] | undefined)[] = [];
    for (const extra of [{}, { handlers: new Handlers() }, { handlers: app().handlers }, {
      handlers: app().handlers,
      caps: ["calls", "server-calls"],
    }]) {
      const { ws } = await establishedQuietly({}, extra);
      const hello = ws.sent[0] as Extract<Frame, { type: "HELLO" }>;
      requested.push(hello.caps);
    }
    expect(requested).toEqual([undefined, undefined, ["server-calls"], ["calls", "server-calls"]]);
  });

  it("stay connected when WELCOME does not grant server-calls", async () => {
    const { connection } = await establishedQuietly({}, { handlers: app().handlers });
    expect(connection.closedWith).toBeUndefined();
  });

  it("answer a server CALL on its stream with the handler's RESULT", async () => {
    const { log, handlers } = app();
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(log).toEqual(["confirm yes"]);
    expect(answers(ws, 1)).toEqual([{ type: "RESULT", data: encodeData("bool", {}, true, "cbor") }]);
  });

  it("hand a NOTIFY to its handler, not to frame events, and send nothing", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly({}, { handlers });
    const frames = vi.fn();
    connection.addEventListener("frame", frames);
    const sent = ws.sent.length;
    ws.receive(notice("at 18:00"));
    await vi.advanceTimersByTimeAsync(0);
    expect([log, frames.mock.calls.length, ws.sent.length]).toEqual([["notice at 18:00"], 0, sent]);
  });

  it("log a NOTIFY with no handler through warn", async () => {
    const warn = vi.fn();
    const { ws } = await establishedQuietly({}, { warn });
    ws.receive(notice("x"));
    expect(warn).toHaveBeenCalledWith('pavia: NOTIFY to unknown method "chat/systemNotice"');
  });

  it("close with PROTOCOL_ERROR on a server stream frame spec 6.1 forbids", async () => {
    const { connection } = await establishedQuietly(GRANTED, { handlers: app().handlers });
    socket().receive({ type: "END" }, 1);
    expect(connection.closedWith).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
  });

  it("run the NOTIFYs of a server lane through the handlers in arrival order with stream 0 (spec 9.2)", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly(LANES, { handlers, caps: ["lanes"] });
    const frames = vi.fn();
    connection.addEventListener("frame", frames);
    const sent = ws.sent.length;
    const order = [message({ type: "LANE_OPEN", lane: 1n }, 1), message(notice("a"), 1), message(notice("b"))];
    ws.onmessage?.({ data: concat([...order, message(notice("c"), 1)]).buffer });
    await vi.advanceTimersByTimeAsync(0);
    expect([log, frames.mock.calls.length, ws.sent.length, connection.closedWith]).toEqual([
      ["notice a", "notice b", "notice c"],
      0,
      sent,
      undefined,
    ]);
  });

  it("close with LIMIT_EXCEEDED when the NOTIFYs of a server lane wait past the bound", async () => {
    const { handlers } = app({ systemNotice: () => new Promise<void>(() => {}) });
    const extra = { handlers, caps: ["lanes"], maxPendingNotifications: 1 };
    const { connection, ws } = await establishedQuietly(LANES, extra);
    ws.receive({ type: "LANE_OPEN", lane: 1n }, 1);
    ws.receive(notice("a"), 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.receive(notice("b"), 1);
    expect(connection.closedWith).toBeUndefined();
    ws.receive(notice("c"), 1);
    expect(connection.closedWith).toMatchObject({ code: CloseCode.LIMIT_EXCEEDED, by: "local" });
  });

  it("close with PROTOCOL_ERROR on a NOTIFY on a server stream that is not a lane, or a lane not granted", async () => {
    const cases: [string, Partial<Welcome>, [Frame, number][]][] = [
      ["a stream the server never opened", LANES, [[notice("x"), 1]]],
      ["a server call stream", { caps: ["server-calls", "lanes"] }, [[confirmCall("no"), 1], [notice("x"), 1]]],
      ["a lane without lanes granted", {}, [[{ type: "LANE_OPEN", lane: 1n }, 1], [notice("x"), 1]]],
    ];
    for (const [name, fields, frames] of cases) {
      const { log, handlers } = app({ confirm: () => new Promise<boolean>(() => {}) });
      const { connection, ws } = await establishedQuietly(fields, { handlers, caps: ["lanes"] });
      for (const [frame, stream] of frames) ws.receive(frame, stream);
      await vi.advanceTimersByTimeAsync(0);
      expect(connection.closedWith, name).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
      expect(log.filter((line) => line.startsWith("notice")), name).toEqual([]);
    }
  });

  it("close with PROTOCOL_ERROR on a NOTIFY on an open client call stream, running no handler (spec 5.6)", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly(LANES, { handlers, caps: ["lanes"] });
    const pending = connection.call(CONFIRM_BACK, ["x"]).catch(() => {});
    await vi.advanceTimersByTimeAsync(0);
    expect(answers(ws, 2).map(({ type }) => type)).toEqual(["CALL"]);
    ws.receive(notice("x"), 2);
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.closedWith).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
    expect(log).toEqual([]);
    await pending;
  });

  it("close with PROTOCOL_ERROR on each frame a callee or a caller may not send on an open call stream", async () => {
    const kinds: [string, number, string][] = [
      ["client call", 2, "RESULT ERROR CREDIT"],
      ["server call", 1, "CANCEL CREDIT"],
    ];
    for (const [kind, stream, passes] of kinds) {
      for (const frame of EVERY_FRAME.filter(({ type }) => type !== "EXTENSION")) {
        const { log, handlers } = app({ confirm: () => new Promise<boolean>(() => {}) });
        const { connection, ws } = await establishedQuietly(LANES, { handlers, caps: ["lanes"] });
        if (stream === 2) void connection.call(CONFIRM_BACK, ["x"]).catch(() => {});
        else ws.receive(confirmCall("x"), 1);
        await vi.advanceTimersByTimeAsync(0);
        ws.receive(frame, stream);
        await vi.advanceTimersByTimeAsync(0);
        const expected = passes.split(" ").includes(frame.type) ? undefined : CloseCode.PROTOCOL_ERROR;
        expect(connection.closedWith?.code, `${frame.type} on ${kind}`).toBe(expected);
        expect(log.filter((line) => line.startsWith("notice")), `${frame.type} on ${kind}`).toEqual([]);
        void connection.close();
      }
    }
  });

  it("start a handler for a CALL that came with WELCOME only after the held events", async () => {
    const order: string[] = [];
    const { handlers } = app({ confirm: () => (order.push("handler"), true) });
    const pending = connect("wss://example.test/rt", options({ handlers, contract: CONTRACT }));
    const ws = socket();
    ws.open();
    const fields = { ...GRANTED, contract: new Uint8Array(32).fill(9) };
    ws.onmessage?.({ data: concat([message(welcome(fields)), message(confirmCall("yes"), 1)]).buffer });
    const connection = await pending;
    order.push("connected");
    connection.addEventListener("contractMismatch", () => order.push("contractMismatch"));
    await vi.advanceTimersByTimeAsync(0);
    expect(order).toEqual(["connected", "contractMismatch", "handler"]);
    expect(answers(ws, 1).map(({ type }) => type)).toEqual(["RESULT"]);
  });

  it("never start a handler for a CALL that came with WELCOME and whose deadline passed before its start", async () => {
    const clock = { t: 0 };
    const { log, handlers } = app();
    const pending = connect("wss://example.test/rt", options({ handlers, now: () => clock.t }));
    const ws = socket();
    ws.open();
    const late = message(confirmCall("yes", { deadline: 5n }), 1);
    ws.onmessage?.({ data: concat([message(welcome(GRANTED)), late]).buffer });
    await pending;
    clock.t = 5;
    await vi.advanceTimersByTimeAsync(0);
    expect(log).toEqual([]);
    expect(answers(ws, 1)).toMatchObject([
      { type: "ERROR", code: BigInt(StatusCode.DEADLINE_EXCEEDED), msg: "deadline exceeded" },
    ]);
    expect((answers(ws, 1)[0] as Extract<Frame, { type: "ERROR" }>).nx).toBeUndefined();
  });

  it("answer DEADLINE_EXCEEDED once the CALL's deadline passed and the handler settled", async () => {
    let context: CallContext | undefined;
    const { handlers } = app({
      confirm: (_, c) => {
        context = c;
        return new Promise((_, reject) => c.signal.addEventListener("abort", () => reject(c.signal.reason)));
      },
    });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    ws.receive(confirmCall("yes", { deadline: 100n }), 1);
    await vi.advanceTimersByTimeAsync(99);
    expect([context?.deadline, context?.signal.aborted]).toEqual([100, false]);
    await vi.advanceTimersByTimeAsync(1);
    expect(answers(ws, 1)).toMatchObject([{ type: "ERROR", code: BigInt(StatusCode.DEADLINE_EXCEEDED) }]);
  });

  it("run a CALL with a deadline above Number.MAX_SAFE_INTEGER ms as one with no deadline", async () => {
    const year = 365 * 24 * 60 * 60 * 1000;
    const quietForYears = { ...GRANTED, hb: BigInt(10 * year), idle: BigInt(10 * year) };
    for (const deadline of [2n ** 64n - 1n, 2n ** 53n + 1n]) {
      const contexts: CallContext[] = [];
      const { handlers } = app({ confirm: (_, c) => (contexts.push(c), new Promise<boolean>(() => {})) });
      const { connection, ws } = await establishedQuietly(quietForYears, { handlers });
      ws.receive(confirmCall("yes", { deadline }), 1);
      await vi.advanceTimersByTimeAsync(0);
      expect([contexts.length, contexts[0]?.deadline], String(deadline)).toEqual([1, undefined]);
      await vi.advanceTimersByTimeAsync(year);
      const state = [contexts[0]?.signal.aborted, answers(ws, 1), connection.closedWith];
      expect(state, String(deadline)).toEqual([false, [], undefined]);
      await connection.close();
    }
  });

  it("keep the largest deadline that is exact once added to the clock, and drop one more", async () => {
    const largest = Number.MAX_SAFE_INTEGER - Date.now();
    const seen: (number | undefined)[] = [];
    for (const deadline of [BigInt(largest), BigInt(largest) + 1n]) {
      const contexts: CallContext[] = [];
      const { handlers } = app({ confirm: (_, c) => (contexts.push(c), new Promise<boolean>(() => {})) });
      const { connection, ws } = await establishedQuietly(GRANTED, { handlers });
      ws.receive(confirmCall("yes", { deadline }), 1);
      await vi.advanceTimersByTimeAsync(0);
      seen.push(contexts.length === 1 ? contexts[0]?.deadline : NaN);
      await connection.close();
    }
    expect(seen).toEqual([largest, undefined]);
  });

  it("never start a handler with less time than the CALL's deadline on a fractional clock", async () => {
    const halfPastEvenMs = () => 2 * Math.floor(Date.now() / 2) + 0.5;
    const contexts: CallContext[] = [];
    const { handlers } = app({ confirm: (_, c) => (contexts.push(c), new Promise<boolean>(() => {})) });
    const { ws } = await establishedQuietly(GRANTED, { handlers, now: halfPastEvenMs });
    ws.receive(confirmCall("yes", { deadline: 2n ** 52n }), 1);
    await vi.advanceTimersByTimeAsync(0);
    const deadline = contexts[0]?.deadline ?? NaN;
    expect([deadline >= 2 ** 52, contexts[0]?.signal.aborted], String(deadline)).toEqual([true, false]);
  });

  it("leave max_calls out of HELLO and run at most the spec 16 default of 100 server calls", async () => {
    const { handlers } = app({ confirm: () => new Promise<boolean>(() => {}) });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    const hello = ws.sent[0] as Extract<Frame, { type: "HELLO" }>;
    expect(hello.limits?.maxCalls).toBeUndefined();
    for (let index = 0; index < 101; index++) ws.receive(confirmCall("yes"), 2 * index + 1);
    await vi.advanceTimersByTimeAsync(0);
    const answered = ws.sentOn.filter(({ stream }) => stream % 2 === 1);
    expect(answered).toMatchObject([
      { stream: 201, frame: { type: "ERROR", code: BigInt(StatusCode.RESOURCE_EXHAUSTED), nx: true } },
    ]);
  });

  it("abort a running handler when the session ends and answer nothing", async () => {
    let signal: AbortSignal | undefined;
    const { handlers } = app({ confirm: (_, c) => ((signal = c.signal), new Promise<boolean>(() => {})) });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "CLOSE", code: 0n });
    expect(signal?.aborted).toBe(true);
    expect(answers(ws, 1)).toEqual([]);
  });

  it("log nothing and answer nothing for a handler that fails after the session ended", async () => {
    const warn = vi.fn();
    const { handlers } = app({
      confirm: (_, c) =>
        new Promise<boolean>((_, reject) => c.signal.addEventListener("abort", () => reject(new TypeError()))),
    });
    const { ws } = await establishedQuietly(GRANTED, { handlers, warn });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "CLOSE", code: 0n });
    await vi.advanceTimersByTimeAsync(0);
    expect([warn.mock.calls, answers(ws, 1)]).toEqual([[], []]);
  });

  it("end with the peer's CLOSE that follows a refused CALL in the same message, sending nothing", async () => {
    const { connection, ws } = await establishedQuietly(GRANTED, { handlers: app().handlers });
    const closes = vi.fn();
    connection.addEventListener("close", closes);
    const missing = { ...confirmCall("yes"), method: "chat/missing" };
    const data = concat([message(missing, 1), message({ type: "CLOSE", code: 0n })]).buffer;
    expect(() => ws.onmessage?.({ data })).not.toThrow();
    expect(connection.closedWith).toMatchObject({ kind: "closed", code: CloseCode.NORMAL, by: "peer" });
    expect([closes.mock.calls.length, answers(ws, 1), ws.closedWith?.code]).toEqual([1, [], 4000]);
  });

  it("sends only CLOSE when a later frame of the message is fatal, handling none of its earlier frames", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly(GRANTED, { handlers });
    const missing = { ...confirmCall("yes"), method: "chat/missing" };
    const sent = ws.sentOn.length;
    const frames = [message(missing, 1), message(confirmCall("yes"), 3), message(confirmCall("yes"), 1)];
    ws.onmessage?.({ data: concat(frames).buffer });
    expect(connection.closedWith).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
    expect(ws.sentOn.slice(sent).map(({ stream, frame }) => [stream, frame.type])).toEqual([[0, "CLOSE"]]);
    await vi.advanceTimersByTimeAsync(0);
    expect(log).toEqual([]);
  });

  it("refuse 5000 CALLs of one message with one ERROR each, in stream order, and stay open", async () => {
    const { connection, ws } = await establishedQuietly(GRANTED, { handlers: app().handlers });
    const missing = { ...confirmCall("yes"), method: "chat/missing" };
    const streams = Array.from({ length: 5000 }, (_, i) => 2 * i + 1);
    const sent = ws.sentOn.length;
    ws.onmessage?.({ data: concat(streams.map((stream) => message(missing, stream))).buffer });
    const replies = ws.sentOn.slice(sent);
    const refused = replies.filter(
      ({ frame }) => frame.type === "ERROR" && frame.nx === true && frame.code === BigInt(StatusCode.UNIMPLEMENTED),
    );
    expect([replies.length, refused.length, connection.closedWith]).toEqual([5000, 5000, undefined]);
    expect(replies.map(({ stream }) => stream)).toEqual(streams);
  });

  it("close with LIMIT_EXCEEDED when more notifications wait than the bound allows", async () => {
    const { handlers } = app({ systemNotice: () => new Promise<void>(() => {}) });
    const { connection, ws } = await establishedQuietly({}, { handlers, maxPendingNotifications: 1 });
    ws.receive(notice("a"));
    await vi.advanceTimersByTimeAsync(0);
    ws.receive(notice("b"));
    expect(connection.closedWith).toBeUndefined();
    ws.receive(notice("c"));
    expect(connection.closedWith).toMatchObject({ code: CloseCode.LIMIT_EXCEEDED, by: "local" });
    expect(ws.closedWith?.code).toBe(4000 + CloseCode.LIMIT_EXCEEDED);
  });

  it("run a burst of 1001 NOTIFYs in one message with a fast handler and stay open", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly({}, { handlers });
    const burst = Array.from({ length: 1001 }, (_, i) => message(notice(`n${i}`)));
    ws.onmessage?.({ data: concat(burst).buffer });
    await vi.advanceTimersByTimeAsync(0);
    expect([log.length, log.at(-1), connection.closedWith]).toEqual([1001, "notice n1000", undefined]);
  });

  it("run a burst of 1001 NOTIFYs that arrives after one NOTIFY settled, and stay open", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly({}, { handlers });
    ws.receive(notice("first"));
    await vi.advanceTimersByTimeAsync(0);
    expect(log).toEqual(["notice first"]);
    const burst = Array.from({ length: 1001 }, (_, i) => message(notice(`n${i}`)));
    ws.onmessage?.({ data: concat(burst).buffer });
    await vi.advanceTimersByTimeAsync(0);
    expect([log.length, log.at(-1), connection.closedWith]).toEqual([1002, "notice n1000", undefined]);
  });

  it("never start the handler of a CALL that the peer's CLOSE in the same message follows", async () => {
    const { log, handlers } = app();
    const { connection, ws } = await establishedQuietly(GRANTED, { handlers });
    const data = concat([message(confirmCall("yes"), 1), message({ type: "CLOSE", code: 0n })]).buffer;
    ws.onmessage?.({ data });
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.closedWith).toMatchObject({ kind: "closed", code: CloseCode.NORMAL, by: "peer" });
    expect([log, answers(ws, 1)]).toEqual([[], []]);
  });

  it("stay open and go on to the next NOTIFY when the warn option throws", async () => {
    const warn = vi.fn(() => {
      throw new Error("warn failed");
    });
    const { log, handlers } = app({
      systemNotice: (text) => {
        if (text === "boom") throw new Error("handler failed");
        log.push(`notice ${text}`);
      },
    });
    const { connection, ws } = await establishedQuietly({}, { handlers, warn });
    ws.receive({ type: "NOTIFY", method: "chat/missing", data: encodeData({ tuple: ["string"] }, {}, ["x"], "cbor") });
    ws.receive(notice("boom"));
    await vi.advanceTimersByTimeAsync(0);
    ws.receive(notice("after"));
    await vi.advanceTimersByTimeAsync(0);
    expect([warn.mock.calls.length, log, connection.closedWith]).toEqual([2, ["notice after"], undefined]);
  });

  it("keep the code and nx of an answer whose message echoes long text, cut to 1024 bytes", async () => {
    const tags: CallSignature = { method: "chat/tags", params: [{ map: "string" }], returns: "bool", types: {} };
    const handlers = new Handlers()
      .call(tags, () => true)
      .call({ ...tags, method: "chat/find" }, () => {
        throw new StatusError(StatusCode.NOT_FOUND, "m".repeat(20000));
      });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    const key = new Uint8Array([0x79, 0x4e, 0x20, ...new TextEncoder().encode("k".repeat(20000))]);
    const data = concat([Uint8Array.of(0x81, 0xa2), key, Uint8Array.of(0x61, 0x61), key, Uint8Array.of(0x61, 0x62)]);
    ws.receive({ type: "CALL", method: "chat/tags", shape: 0n, data }, 1);
    const empty = encodeData({ tuple: [{ map: "string" }] }, {}, [new Map()], "cbor");
    ws.receive({ type: "CALL", method: "chat/find", shape: 0n, data: empty }, 3);
    await vi.advanceTimersByTimeAsync(0);
    const errors = [1, 3].map((stream) => answers(ws, stream)[0] as Extract<Frame, { type: "ERROR" }>);
    expect(errors.map((e) => [e.code, e.nx ?? false, new TextEncoder().encode(e.msg).length <= 1024])).toEqual([
      [BigInt(StatusCode.INVALID_ARGUMENT), true, true],
      [BigInt(StatusCode.NOT_FOUND), false, true],
    ]);
    expect(errors[1]?.msg).toBe("m".repeat(1024));
  });

  it("keep the code of a thrown StatusError whose message has no UTF-8 form, with no message", async () => {
    const { handlers } = app({
      confirm: () => {
        throw new StatusError(StatusCode.NOT_FOUND, "gone \ud800");
      },
    });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(answers(ws, 1)).toMatchObject([{ type: "ERROR", code: BigInt(StatusCode.NOT_FOUND), msg: "" }]);
  });

  it("answer the generic INTERNAL and warn for a StatusError whose metadata does not encode", async () => {
    const warn = vi.fn();
    const { handlers } = app({
      confirm: () => {
        throw new StatusError(StatusCode.NOT_FOUND, "gone", { meta: new Map([["Bad", "v"]]) });
      },
    });
    const { ws } = await establishedQuietly(GRANTED, { handlers, warn });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(answers(ws, 1)).toMatchObject([{ type: "ERROR", code: BigInt(StatusCode.INTERNAL), msg: "internal error" }]);
    expect(warn).toHaveBeenCalledWith("pavia: CALL chat/confirm failed: EncodeError");
  });

  it("answer the generic INTERNAL and warn once for a StatusError whose metadata is not a Map", async () => {
    const warn = vi.fn();
    const rejections = vi.fn();
    process.on("unhandledRejection", rejections);
    const { handlers } = app({
      confirm: () => {
        throw new StatusError(StatusCode.NOT_FOUND, "gone", { meta: {} as never });
      },
    });
    const { ws } = await establishedQuietly(GRANTED, { handlers, warn });
    ws.receive(confirmCall("yes"), 1);
    await vi.advanceTimersByTimeAsync(0);
    await new Promise((resolve) => REAL_IMMEDIATE(resolve));
    process.off("unhandledRejection", rejections);
    expect(answers(ws, 1)).toMatchObject([{ type: "ERROR", code: BigInt(StatusCode.INTERNAL), msg: "internal error" }]);
    const warned = [["pavia: CALL chat/confirm failed: TypeError"]];
    expect([warn.mock.calls, rejections.mock.calls.length]).toEqual([warned, 0]);
  });

  it("refuse a queue bound that is not a positive integer before opening a socket", () => {
    expect(() => connect("wss://example.test/rt", options({ maxPendingNotifyBytes: 0 }))).toThrow(RangeError);
    expect(FakeSocket.count).toBe(0);
  });

  it("connect with a byte bound below max_frame, with and without handlers", () => {
    const limits = { maxFrame: 8n << 20n };
    for (const extra of [{ limits }, { limits, handlers: app().handlers }, { limits, maxPendingNotifyBytes: 1000 }]) {
      expect(() => connect("wss://example.test/rt", options(extra))).not.toThrow();
    }
  });

  it("decode the arguments a generated handler receives", async () => {
    const seen: unknown[] = [];
    const { handlers } = app({ confirm: (prompt) => (seen.push(prompt), false) });
    const { ws } = await establishedQuietly(GRANTED, { handlers });
    ws.receive(confirmCall("Delete?"), 1);
    await vi.advanceTimersByTimeAsync(0);
    const [answer] = answers(ws, 1) as Extract<Frame, { type: "RESULT" }>[];
    expect([seen, decodeData("bool", {}, answer?.data ?? new Uint8Array(), "cbor")]).toEqual([["Delete?"], false]);
  });
});

describe("errors a server-call handler lets through", () => {
  const ASK: CallSignature = { method: "chat/ask", params: [], returns: "bool", error: "string", types: {} };
  const LOOKUP: CallSignature = { method: "users/lookup", params: [], returns: "bool", error: "string", types: {} };
  const SECRET = "secret path";
  const received: Frame = {
    type: "ERROR",
    code: BigInt(StatusCode.NOT_FOUND),
    msg: SECRET,
    meta: new Map([["trace", SECRET]]),
    data: encodeData("string", {}, SECRET, "cbor"),
  };

  async function relay(run: (connection: Connection) => Promise<unknown>, extra = {}) {
    const warn = vi.fn();
    const holder: { connection?: Connection } = {};
    const handlers = new Handlers().call(ASK, () => run(holder.connection as Connection));
    const { connection, ws } = await establishedQuietly(GRANTED, { handlers, warn, ...extra });
    holder.connection = connection;
    ws.receive({ type: "CALL", method: "chat/ask", shape: 0n, data: encodeData({ tuple: [] }, {}, [], "cbor") }, 1);
    await vi.advanceTimersByTimeAsync(0);
    if (answers(ws, 2).length !== 0) ws.receive(received, 2);
    await vi.advanceTimersByTimeAsync(0);
    return { answer: answers(ws, 1), warn };
  }

  const generic = [{ type: "ERROR", code: BigInt(StatusCode.INTERNAL), msg: "internal error", data: new Uint8Array() }];

  it("answer the generic INTERNAL for an ERROR received on a call the handler made", async () => {
    const { answer, warn } = await relay((connection) => connection.call(LOOKUP, []));
    expect(answer).toEqual(generic);
    expect(warn.mock.calls).toEqual([["pavia: CALL chat/ask failed: StatusError"]]);
  });

  it("answer the generic INTERNAL for a call this client refused to send", async () => {
    const { answer } = await relay((connection) => connection.call(LOOKUP, ["extra"]));
    expect(answer).toEqual(generic);
  });

  it("send a StatusError the handler throws of its own as given", async () => {
    const { answer } = await relay(async (connection) => {
      try {
        return await connection.call(LOOKUP, []);
      } catch (error) {
        const { code, message } = error as StatusError;
        throw new StatusError(code, `lookup: ${message}`, { detail: "gone" });
      }
    });
    const data = encodeData("string", {}, "gone", "cbor");
    expect(answer).toEqual([{ type: "ERROR", code: BigInt(StatusCode.NOT_FOUND), msg: `lookup: ${SECRET}`, data }]);
  });

  it("disclose only the received message, with no metadata or detail, under discloseInternalErrors", async () => {
    const { answer } = await relay((connection) => connection.call(LOOKUP, []), { discloseInternalErrors: true });
    expect(answer).toEqual([{ type: "ERROR", code: BigInt(StatusCode.INTERNAL), msg: SECRET, data: new Uint8Array() }]);
  });
});

describe("streaming server calls over a connection", () => {
  const FEED: ServerStreamSignature = { method: "chat/feed", params: [], yields: "u32", types: {} };
  const HIGH_WATER = 1_048_576;
  const caps = { caps: ["server-calls", "streams"] };

  function feedCall(): Frame {
    return { type: "CALL", method: "chat/feed", shape: 1n, data: encodeData({ tuple: [] }, {}, [], "cbor") };
  }

  function written(ws: FakeSocket): string[] {
    return ws.sentOn.filter(({ stream }) => stream !== 0).map(({ stream, frame }) => `${stream} ${frame.type}`);
  }

  it("sends every item of a server-stream handler, each pulled once the one before it has left, then END", async () => {
    const handlers = new Handlers().serverStream(FEED, () => [1, 2, 3]);
    const { ws } = await establishedQuietly(caps, { handlers });
    ws.receive(feedCall(), 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(written(ws)).toEqual(["1 ITEM", "1 ITEM", "1 ITEM", "1 END"]);
  });

  it("holds the ITEM while the socket's buffer is full, and answers a CANCEL ahead of it", async () => {
    const handlers = new Handlers().serverStream(FEED, () => [1, 2, 3]);
    const { ws } = await establishedQuietly(caps, { handlers });
    ws.bufferedAmount = HIGH_WATER;
    ws.receive(feedCall(), 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(written(ws)).toEqual([]);
    ws.receive({ type: "CANCEL" }, 1);
    await vi.advanceTimersByTimeAsync(0);
    expect(written(ws)).toEqual(["1 ERROR"]);
    ws.bufferedAmount = 0;
    await vi.advanceTimersByTimeAsync(64);
    expect(written(ws)).toEqual(["1 ERROR"]);
  });

  it("drops the held ITEM at a CANCEL, before the handler's return() settles", async () => {
    let finish: () => void = () => {};
    const returned = new Promise<IteratorResult<unknown>>((resolve) => {
      finish = () => resolve({ done: true, value: undefined });
    });
    const handlers = new Handlers().serverStream(FEED, () => ({
      [Symbol.asyncIterator]: () => ({
        next: async (): Promise<IteratorResult<unknown>> => ({ done: false, value: 1 }),
        return: () => returned,
      }),
    }));
    const { ws } = await establishedQuietly(caps, { handlers });
    ws.bufferedAmount = HIGH_WATER;
    ws.receive(feedCall(), 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "CANCEL" }, 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.bufferedAmount = 0;
    await vi.advanceTimersByTimeAsync(64);
    expect(written(ws)).toEqual([]);
    finish();
    await vi.advanceTimersByTimeAsync(0);
    expect(written(ws)).toEqual(["1 ERROR"]);
  });

  it("forgets a bidi call in the session when its deadline passes after its END, bounding open calls", async () => {
    const TALK: BidiStreamSignature = { method: "chat/talk", params: [], accepts: "u32", yields: "u32", types: {} };
    const handlers = new Handlers().bidiStream(TALK, () => [1]);
    const { connection, ws } = await establishedQuietly(caps, { handlers, limits: { maxCalls: 1n } });
    const { session } = connection as unknown as { session: { openCalls: Map<number, unknown> } };
    const openCalls = () => session.openCalls;
    const data = encodeData({ tuple: [] }, {}, [], "cbor");
    const talk = (stream: number): void =>
      ws.receive({ type: "CALL", method: "chat/talk", shape: 3n, deadline: 100n, data }, stream);
    for (const stream of [1, 3, 5]) {
      talk(stream);
      await vi.advanceTimersByTimeAsync(0);
      expect(written(ws).filter((line) => line.startsWith(`${stream} `))).toEqual([`${stream} ITEM`, `${stream} END`]);
      await vi.advanceTimersByTimeAsync(100);
      expect(openCalls().size).toBe(0);
    }
    ws.receive({ type: "ITEM", data: encodeData("u32", {}, 9, "cbor") }, 1);
    ws.receive({ type: "END" }, 3);
    ws.receive({ type: "CANCEL" }, 5);
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.closedWith).toBeUndefined();
    expect(written(ws)).toEqual(["1 ITEM", "1 END", "3 ITEM", "3 END", "5 ITEM", "5 END"]);
  });

  it("goes on with the next item once the held ITEM leaves", async () => {
    const handlers = new Handlers().serverStream(FEED, () => [1, 2]);
    const { ws } = await establishedQuietly(caps, { handlers });
    ws.bufferedAmount = HIGH_WATER;
    ws.receive(feedCall(), 1);
    await vi.advanceTimersByTimeAsync(0);
    ws.bufferedAmount = 0;
    await vi.advanceTimersByTimeAsync(64);
    expect(written(ws)).toEqual(["1 ITEM", "1 ITEM", "1 END"]);
  });
});
