import { runInNewContext } from "node:vm";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Calls } from "../src/calls.js";
import {
  type CallSignature,
  CloseCode,
  type Connection,
  encodeData,
  type Frame,
  Handlers,
  StatusCode,
} from "../src/index.js";
import { establishedQuietly, FakeSocket } from "./fake-socket.js";
import { call, harness } from "./inbound-harness.js";
import { failure, listening, welcome } from "./support.js";

const TYPES = { Problem: { struct: { fields: [{ name: "reason", type: "string" as const }] } } };

const SEND: CallSignature = {
  method: "chat/send",
  params: ["string", "u32"],
  returns: "u64",
  error: { ref: "Problem" },
  types: TYPES,
};

const PING: CallSignature = { method: "ping", params: [], returns: "unit", types: {} };

function data(type: CallSignature["returns"], value: unknown): Uint8Array {
  return encodeData(type, TYPES, value, "cbor");
}

function result(value: unknown, type: CallSignature["returns"] = "u64", meta?: Map<string, string>): Frame {
  return { type: "RESULT", data: data(type, value), ...(meta === undefined ? {} : { meta }) };
}

function error(code: bigint, fields: Partial<Extract<Frame, { type: "ERROR" }>> = {}): Frame {
  return { type: "ERROR", code, msg: "no", data: new Uint8Array(), ...fields };
}

function callsOn(ws: FakeSocket): { stream: number; frame: Frame }[] {
  return ws.sentOn.filter(({ frame }) => frame.type === "CALL" || frame.type === "CANCEL");
}

async function settledWithin(promise: Promise<unknown>): Promise<boolean> {
  let done = false;
  promise.then(
    () => (done = true),
    () => (done = true),
  );
  await vi.advanceTimersByTimeAsync(0);
  return done;
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("call", () => {
  it("sends CALL with the method, shape 0 and the arguments, and resolves with the RESULT", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(SEND, ["hi", 7]);
    const args = encodeData({ tuple: ["string", "u32"] }, {}, ["hi", 7], "cbor");
    expect(callsOn(ws)).toEqual([{ stream: 2, frame: { type: "CALL", method: "chat/send", shape: 0n, data: args } }]);
    ws.receive(result(42n), 2);
    await expect(pending).resolves.toBe(42n);
  });

  it("sends an empty array for a method without parameters and decodes unit as null", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(PING, []);
    expect(callsOn(ws)[0]?.frame).toMatchObject({ type: "CALL", method: "ping", data: new Uint8Array([0x80]) });
    ws.receive(result(null, "unit"), 2);
    await expect(pending).resolves.toBeNull();
  });

  it("uses stream IDs 2 and 4 for two calls at once, and answers each on its own stream", async () => {
    const { connection, ws } = await establishedQuietly();
    const first = connection.call(SEND, ["a", 1]);
    const second = connection.call(SEND, ["b", 2]);
    expect(callsOn(ws).map(({ stream }) => stream)).toEqual([2, 4]);
    ws.receive(result(4n), 4);
    ws.receive(result(2n), 2);
    await expect(Promise.all([first, second])).resolves.toEqual([2n, 4n]);
  });

  it("sends CANCEL on abort, rejects with CANCELLED, and keeps the stream until the terminal frame", async () => {
    const { connection, ws } = await establishedQuietly({ limits: { ...welcome().limits, maxCalls: 1n } });
    const controller = new AbortController();
    const pending = connection.call(SEND, ["a", 1], { signal: controller.signal });
    controller.abort();
    expect(callsOn(ws).at(-1)).toEqual({ stream: 2, frame: { type: "CANCEL" } });
    const cancelled = await failure(pending);
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, false]);
    const busy = await failure(connection.call(SEND, ["b", 2]));
    expect([busy.code, busy.nx]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true]);
    ws.receive({ type: "ITEM", data: new Uint8Array([0x01]) }, 2);
    ws.receive(error(BigInt(StatusCode.CANCELLED)), 2);
    expect(connection.closedWith).toBeUndefined();
    const next = connection.call(SEND, ["c", 3]);
    expect(callsOn(ws).at(-1)?.stream).toBe(4);
    ws.receive(result(3n), 4);
    await expect(next).resolves.toBe(3n);
  });

  it("sends nothing for a signal already aborted, and rejects with CANCELLED and nx", async () => {
    const { connection, ws } = await establishedQuietly();
    const sent = ws.sent.length;
    const cancelled = await failure(connection.call(SEND, ["a", 1], { signal: AbortSignal.abort() }));
    expect([cancelled.code, cancelled.nx, ws.sent.length]).toEqual([StatusCode.CANCELLED, true, sent]);
  });

  it("sends the deadline and rejects with DEADLINE_EXCEEDED after it, sending CANCEL", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(SEND, ["a", 1], { deadline: 99.5 });
    expect(callsOn(ws)[0]?.frame).toMatchObject({ type: "CALL", deadline: 100n });
    await vi.advanceTimersByTimeAsync(99);
    expect(await settledWithin(pending)).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    const expired = await failure(pending);
    expect([expired.code, expired.nx]).toEqual([StatusCode.DEADLINE_EXCEEDED, false]);
    expect(callsOn(ws).at(-1)).toEqual({ stream: 2, frame: { type: "CANCEL" } });
  });

  it("expires each call at its own deadline", async () => {
    const { connection } = await establishedQuietly();
    const late = failure(connection.call(SEND, ["a", 1], { deadline: 100 }));
    const early = failure(connection.call(SEND, ["b", 2], { deadline: 50 }));
    await vi.advanceTimersByTimeAsync(50);
    expect((await early).code).toBe(StatusCode.DEADLINE_EXCEEDED);
    expect(await settledWithin(late)).toBe(false);
    await vi.advanceTimersByTimeAsync(50);
    expect((await late).code).toBe(StatusCode.DEADLINE_EXCEEDED);
  });

  it("removes its abort listener however the call ends", async () => {
    const { connection, ws } = await establishedQuietly();
    const ends: ((stream: number) => void)[] = [
      (stream) => ws.receive(result(1n), stream),
      (stream) => ws.receive(error(5n), stream),
      () => vi.advanceTimersByTime(100),
      () => ws.receive({ type: "CLOSE", code: 0n }),
    ];
    for (const [index, end] of ends.entries()) {
      const signal = new AbortController().signal;
      const removed = vi.spyOn(signal, "removeEventListener");
      const pending = connection.call(SEND, ["a", 1], { signal, deadline: 100 }).catch(() => {});
      end(2 + 2 * index);
      await pending;
      expect(removed, `end ${index}`).toHaveBeenCalledWith("abort", expect.any(Function));
    }
  });

  it("withdraws a call whose signal aborts while the call is being set up, sending nothing", async () => {
    const { connection, ws } = await establishedQuietly();
    const controller = new AbortController();
    const meta = {
      get "x-id"() {
        controller.abort();
        return "1";
      },
    };
    const cancelled = await failure(connection.call(SEND, ["a", 1], { signal: controller.signal, meta }));
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, true]);
    expect(callsOn(ws)).toEqual([]);
  });

  it("clears the deadline and the abort listener once the call completes", async () => {
    const { connection, ws } = await establishedQuietly();
    const controller = new AbortController();
    const pending = connection.call(SEND, ["a", 1], { deadline: 100, signal: controller.signal });
    ws.receive(result(1n), 2);
    await expect(pending).resolves.toBe(1n);
    controller.abort();
    await vi.advanceTimersByTimeAsync(200);
    expect(callsOn(ws).filter(({ frame }) => frame.type === "CANCEL")).toEqual([]);
  });

  it("refuses a deadline that is not a positive number of milliseconds", async () => {
    const { connection } = await establishedQuietly();
    for (const deadline of [0, -1, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 60]) {
      await expect(connection.call(SEND, ["a", 1], { deadline })).rejects.toThrow(RangeError);
    }
  });

  it("hands RESULT trailers to onTrailers and puts ERROR meta on the error", async () => {
    const { connection, ws } = await establishedQuietly();
    const trailers: unknown[] = [];
    const ok = connection.call(SEND, ["a", 1], { onTrailers: (meta) => trailers.push(meta) });
    ws.receive(result(1n, "u64", new Map([["x-cost", "3"]])), 2);
    await expect(ok).resolves.toBe(1n);
    expect(trailers).toEqual([new Map([["x-cost", "3"]])]);
    const failed = connection.call(SEND, ["b", 2]);
    ws.receive(error(5n, { meta: new Map([["x-trace", "t"]]) }), 4);
    expect((await failure(failed)).meta).toEqual(new Map([["x-trace", "t"]]));
  });

  it("rejects with what onTrailers throws", async () => {
    const { connection, ws } = await establishedQuietly();
    const boom = new Error("boom");
    const pending = connection.call(SEND, ["a", 1], {
      onTrailers: () => {
        throw boom;
      },
    });
    ws.receive(result(1n, "u64", new Map([["x-cost", "3"]])), 2);
    await expect(pending).rejects.toBe(boom);
  });

  it("sends call metadata and refuses a name outside [a-z0-9-] or a value that is not text or bytes", async () => {
    const { connection, ws } = await establishedQuietly();
    void connection.call(SEND, ["a", 1], { meta: { "x-id": "1", "x-raw": new Uint8Array([1]) } });
    expect(callsOn(ws)[0]?.frame).toMatchObject({
      meta: new Map<string, string | Uint8Array>([
        ["x-id", "1"],
        ["x-raw", new Uint8Array([1])],
      ]),
    });
    const sent = ws.sent.length;
    const bad = await failure(connection.call(SEND, ["a", 1], { meta: { "X-Bad": "1" } }));
    expect([bad.code, bad.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
    const value = await failure(connection.call(SEND, ["a", 1], { meta: new Map([["x-n", 1 as never]]) }));
    expect([value.code, value.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
    for (const odd of [1n, Symbol("x")]) {
      const refused = await failure(connection.call(SEND, ["a", 1], { meta: new Map([[odd as never, "x"]]) }));
      const message = `metadata name of type ${typeof odd} is not [a-z0-9-] text`;
      expect([refused.code, refused.message]).toEqual([StatusCode.INVALID_ARGUMENT, message]);
    }
    const key = await failure(connection.call(SEND, ["a", 1], { meta: new Map([[1 as never, "x"]]) }));
    expect([key.code, key.nx, key.message, ws.sent.length]).toEqual([
      StatusCode.INVALID_ARGUMENT,
      true,
      "metadata name of type number is not [a-z0-9-] text",
      sent,
    ]);
  });

  it("reads metadata from a Map of another realm", async () => {
    const { connection, ws } = await establishedQuietly();
    const foreign = runInNewContext('new Map([["x-id", "1"]])') as Map<string, string>;
    expect(foreign instanceof Map).toBe(false);
    void connection.call(SEND, ["a", 1], { meta: foreign });
    expect(callsOn(ws)[0]?.frame).toMatchObject({ meta: new Map([["x-id", "1"]]) });
    const fake = { [Symbol.toStringTag]: "Map", entries: () => [["x-id", "1"]].values() };
    const refused = await failure(connection.call(SEND, ["b", 2], { meta: fake as never }));
    expect([refused.code, refused.nx, callsOn(ws).length]).toEqual([StatusCode.INVALID_ARGUMENT, true, 1]);
  });

  it("refuses arguments of the wrong count or type before sending", async () => {
    const { connection, ws } = await establishedQuietly();
    const sent = ws.sent.length;
    for (const args of [["a"], ["a", 1, 2], ["a", "not a number"]]) {
      const refused = await failure(connection.call(SEND, args));
      expect([refused.code, refused.nx]).toEqual([StatusCode.INVALID_ARGUMENT, true]);
    }
    expect(ws.sent.length).toBe(sent);
  });

  it("refuses an any argument holding bytes on a json session before sending", async () => {
    const { connection, ws } = await establishedQuietly({ codec: "json" }, { codecs: ["json"] });
    const sent = ws.sent.length;
    const blob: CallSignature = { method: "chat/blob", params: ["any"], returns: "unit", types: {} };
    const refused = await failure(connection.call(blob, [{ kind: "bytes", value: new Uint8Array([1]) }]));
    expect([refused.code, refused.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
  });

  it("refuses an open enum's catch-all as an argument on a json session before sending", async () => {
    const { connection, ws } = await establishedQuietly({ codec: "json" }, { codecs: ["json"] });
    const sent = ws.sent.length;
    const types = { Status: { enum: { variants: [{ name: "Idle" }], open: true } } };
    const status: CallSignature = { method: "chat/status", params: [{ ref: "Status" }], returns: "unit", types };
    const refused = await failure(connection.call(status, [{ kind: "Unknown", name: "Gone" }]));
    expect([refused.code, refused.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
  });

  it("refuses a CALL whose header is above 16 KiB before sending, and leaves its stream ID unopened", async () => {
    const { connection, ws } = await establishedQuietly();
    const sent = ws.sent.length;
    const refused = await failure(connection.call(SEND, ["a", 1], { meta: { "x-big": "x".repeat(17_000) } }));
    expect([refused.code, refused.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
    ws.receive(result(1n), 2);
    expect(connection.closedWith).toMatchObject({ code: CloseCode.PROTOCOL_ERROR, by: "local" });
  });

  it("gives the next call the stream ID a refused CALL did not take", async () => {
    const { connection, ws } = await establishedQuietly();
    void connection.call(SEND, ["a", 1], { meta: { "x-big": "x".repeat(17_000) } }).catch(() => {});
    const next = connection.call(SEND, ["b", 2]);
    expect(callsOn(ws).map(({ stream }) => stream)).toEqual([2]);
    ws.receive(result(2n), 2);
    await expect(next).resolves.toBe(2n);
  });

  it("measures the local deadline from the call, before its arguments are encoded", async () => {
    const { connection } = await establishedQuietly();
    const slow: CallSignature = {
      method: "slow",
      params: [{ struct: { fields: [{ name: "text", type: "string" }] } }],
      returns: "unit",
      types: {},
    };
    const started = Date.now();
    const arg = {
      get text() {
        vi.setSystemTime(started + 60);
        return "x";
      },
    };
    const pending = failure(connection.call(slow, [arg], { deadline: 100 }));
    await vi.advanceTimersByTimeAsync(39);
    expect(await settledWithin(pending)).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect((await pending).code).toBe(StatusCode.DEADLINE_EXCEEDED);
  });

  it("refuses a call over max_calls unsent, RESOURCE_EXHAUSTED nx (8.4; 6.5 binds the callee)", async () => {
    const { connection, ws } = await establishedQuietly({ limits: { ...welcome().limits, maxCalls: 2n } });
    void connection.call(SEND, ["a", 1]);
    void connection.call(SEND, ["b", 2]);
    const sent = ws.sent.length;
    const refused = await failure(connection.call(SEND, ["c", 3]));
    expect([refused.code, refused.nx, ws.sent.length]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true, sent]);
  });

  it("exposes an ERROR's code, message, typed detail and nx", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(SEND, ["a", 1]);
    ws.receive(error(7n, { msg: "denied", nx: true, data: data({ ref: "Problem" }, { reason: "banned" }) }), 2);
    const denied = await failure(pending);
    expect([denied.code, denied.message, denied.detail, denied.nx]).toEqual([
      StatusCode.PERMISSION_DENIED,
      "denied",
      { reason: "banned" },
      true,
    ]);
  });

  it("maps an unknown status code and OK in an ERROR to UNKNOWN", async () => {
    const { connection, ws } = await establishedQuietly();
    for (const [stream, code] of [
      [2, 99n],
      [4, 0n],
    ] as const) {
      const pending = connection.call(SEND, ["a", 1]);
      ws.receive(error(code), stream);
      expect((await failure(pending)).code).toBe(StatusCode.UNKNOWN);
    }
  });

  it("completes with INTERNAL on a RESULT or ERROR detail that does not decode, and goes on", async () => {
    const { connection, ws } = await establishedQuietly();
    const undecodable = connection.call(SEND, ["a", 1]);
    ws.receive({ type: "RESULT", data: data("string", "not a u64") }, 2);
    const internal = await failure(undecodable);
    expect([internal.code, internal.nx]).toEqual([StatusCode.INTERNAL, false]);
    const badDetail = connection.call(SEND, ["b", 2]);
    ws.receive(error(9n, { data: data("u64", 1n) }), 4);
    expect((await failure(badDetail)).code).toBe(StatusCode.INTERNAL);
    const noErrorType = connection.call(PING, []);
    ws.receive(error(9n, { data: data("u64", 1n) }), 6);
    expect((await failure(noErrorType)).code).toBe(StatusCode.INTERNAL);
    const next = connection.call(SEND, ["c", 3]);
    ws.receive(result(8n), 8);
    await expect(next).resolves.toBe(8n);
    expect(connection.closedWith).toBeUndefined();
  });

  it("rejects open calls with UNAVAILABLE when the session ends, and later calls with nx", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(SEND, ["a", 1], { deadline: 1000 });
    ws.receive({ type: "CLOSE", code: 7n });
    const lost = await failure(pending);
    expect([lost.code, lost.nx]).toEqual([StatusCode.UNAVAILABLE, false]);
    const late = await failure(connection.call(SEND, ["b", 2]));
    expect([late.code, late.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
  });
});

describe("frames on client streams", () => {
  function closesWithProtocolError(connection: Connection): void {
    expect(connection.closedWith).toMatchObject({ kind: "closed", by: "local", code: CloseCode.PROTOCOL_ERROR });
  }

  it("closes the session for a frame on a client stream not yet opened", async () => {
    const { connection, ws } = await establishedQuietly();
    ws.receive(result(1n), 2);
    closesWithProtocolError(connection);
  });

  it("ignores a frame for a call stream that has completed", async () => {
    const { connection, ws } = await establishedQuietly();
    const pending = connection.call(SEND, ["a", 1]);
    ws.receive(result(1n), 2);
    await pending;
    ws.receive(result(2n), 2);
    ws.receive({ type: "CREDIT", credit: 10n } as Frame, 2);
    expect(connection.closedWith).toBeUndefined();
  });

  it("closes for a server CALL or LANE_OPEN on an open, a cancelled or a completed client stream", async () => {
    const caps = { caps: ["server-calls", "lanes"] };
    const openings: Frame[] = [
      { type: "CALL", method: "x", shape: 0n, data: new Uint8Array([0x80]) },
      { type: "LANE_OPEN", lane: 1n },
    ];
    const before: ((connection: Connection, ws: FakeSocket) => Promise<void>)[] = [
      async (connection) => void connection.call(SEND, ["a", 1]).catch(() => {}),
      async (connection) => {
        const controller = new AbortController();
        void connection.call(SEND, ["a", 1], { signal: controller.signal }).catch(() => {});
        controller.abort();
      },
      async (connection, ws) => {
        const done = connection.call(SEND, ["a", 1]);
        ws.receive(result(1n), 2);
        await done;
      },
    ];
    for (const opening of openings) {
      for (const setUp of before) {
        const { connection, ws } = await establishedQuietly(caps, caps);
        await setUp(connection, ws);
        await vi.advanceTimersByTimeAsync(5);
        ws.receive(opening, 2);
        closesWithProtocolError(connection);
      }
    }
  });

  it("ignores CREDIT on an open call and closes for an ITEM, END, CALL or CANCEL on it", async () => {
    for (const frame of [
      { type: "ITEM", data: new Uint8Array([1]) },
      { type: "END" },
      { type: "CALL", method: "x", shape: 0n, data: new Uint8Array([0x80]) },
      { type: "CANCEL" },
    ] as Frame[]) {
      const { connection, ws } = await establishedQuietly();
      void connection.call(SEND, ["a", 1]).catch(() => {});
      ws.receive({ type: "CREDIT", credit: 10n } as Frame, 2);
      expect(connection.closedWith).toBeUndefined();
      ws.receive(frame, 2);
      closesWithProtocolError(connection);
    }
  });
});

describe("local deadline on a fractional clock", () => {
  function callsAt(now: number): { calls: Calls; opened: Frame[] } {
    const opened: Frame[] = [];
    const calls = new Calls({
      codec: "cbor",
      maxCalls: 100n,
      ended: false,
      sequenced: false,
      streams: false,
      open: (frame) => {
        opened.push(frame);
        return { id: undefined };
      },
      send: () => {},
      withdraw: () => false,
      flush: () => {},
      now: () => now,
      sendWindow: () => undefined,
      defer: (task) => task(),
    });
    return { calls, opened };
  }

  it("rounds the clock up before adding the deadline, as the callee does", async () => {
    const wait: CallSignature = { method: "chat/wait", params: [], returns: "unit", types: {} };
    const { calls } = callsAt(0.5);
    void calls.call(wait, [], { deadline: 2 ** 52 }).catch(() => {});
    const { inbound, state } = harness(new Handlers().call(wait, () => new Promise<null>(() => {})));
    state.clock = 0.5;
    inbound.receive(1, call("chat/wait", [], [], { deadline: 2n ** 52n }));
    await vi.advanceTimersByTimeAsync(0);
    expect([calls.pollTimeout(), inbound.pollTimeout()]).toEqual([4503599627370497, 4503599627370497]);
  });

  it("runs no local timer when the rounded clock plus the deadline passes 2^53 - 1, and still sends it", () => {
    const { calls, opened } = callsAt(0.5);
    void calls.call(PING, [], { deadline: Number.MAX_SAFE_INTEGER }).catch(() => {});
    expect(calls.pollTimeout()).toBeUndefined();
    expect(opened).toMatchObject([{ type: "CALL", deadline: 9007199254740991n }]);
  });
});

describe("calls and their streams", () => {
  interface Handle {
    id: number | undefined;
  }

  function host(maxCalls = 100n) {
    const handles: Handle[] = [];
    const withdrawn: Handle[] = [];
    const sentOn: [Handle | number, Frame][] = [];
    const calls = new Calls({
      codec: "cbor",
      maxCalls,
      ended: false,
      sequenced: false,
      streams: false,
      open: () => {
        const handle: Handle = { id: undefined };
        handles.push(handle);
        return handle;
      },
      send: (stream, frame) => void sentOn.push([stream as Handle | number, frame]),
      withdraw: (stream) => {
        withdrawn.push(stream as Handle);
        return stream.id === undefined;
      },
      flush: () => {},
      now: () => 0,
      sendWindow: () => undefined,
      defer: (task) => task(),
    });
    const left = (index: number, id: number) => {
      const handle = handles[index] as Handle;
      handle.id = id;
      calls.opened(handle);
      return handle;
    };
    return { calls, handles, withdrawn, sentOn, left };
  }

  it("finds a call by the ID its CALL left with, nothing before it left and nothing once it completed", async () => {
    const { calls, left } = host();
    const pending = calls.call(PING, []);
    expect(calls.receive(4, result(null, "unit"))).toBe("ignored");
    left(0, 4);
    expect(calls.receive(4, result(null, "unit"))).toBe("handled");
    await expect(pending).resolves.toBeNull();
    expect(calls.receive(4, result(null, "unit"))).toBe("ignored");
  });

  it("rejects with nx the calls whose CALL an ending dropped, and without nx those whose CALL left", async () => {
    const { calls, left } = host();
    const sent = failure(calls.call(PING, []));
    const dropped = failure(calls.call(PING, []));
    left(0, 2);
    calls.end();
    expect(calls.receive(2, result(null, "unit"))).toBe("ignored");
    expect(await sent).toMatchObject({ code: StatusCode.UNAVAILABLE, nx: false, message: "the session ended" });
    const unsent = { code: StatusCode.UNAVAILABLE, nx: true, message: "the session ended before the CALL was sent" };
    expect(await dropped).toMatchObject(unsent);
  });

  it("rejects UNAVAILABLE nx, not RESOURCE_EXHAUSTED, when a getter ends the session at max_calls", async () => {
    const opened: Frame[] = [];
    const state = { ended: false };
    const calls = new Calls({
      codec: "cbor",
      maxCalls: 1n,
      get ended() {
        return state.ended;
      },
      sequenced: false,
      streams: false,
      open: (frame) => {
        opened.push(frame);
        return { id: undefined };
      },
      send: () => {},
      withdraw: () => false,
      flush: () => {},
      now: () => 0,
      sendWindow: () => undefined,
      defer: (task) => task(),
    });
    void calls.call(PING, []).catch(() => {});
    const meta = {
      get trace() {
        state.ended = true;
        return "t1";
      },
    };
    const error = await failure(calls.call(PING, [], { meta }));
    expect([error.code, error.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
    expect(opened).toHaveLength(1);
  });

  it("withdraws a call aborted before its CALL left, sends no CANCEL and frees its max_calls place", async () => {
    const { calls, handles, withdrawn, sentOn } = host(1n);
    const controller = new AbortController();
    const aborted = failure(calls.call(PING, [], { signal: controller.signal }));
    controller.abort();
    expect(await aborted).toMatchObject({ code: StatusCode.CANCELLED, nx: true });
    expect([withdrawn.length, withdrawn[0] === handles[0], sentOn]).toEqual([1, true, []]);
    void calls.call(PING, []).catch(() => {});
    expect(handles).toHaveLength(2);
  });

  it("sends CANCEL on the stream of a call aborted after its CALL left, and keeps its place", async () => {
    const { calls, handles, sentOn, left } = host(1n);
    const controller = new AbortController();
    const aborted = failure(calls.call(PING, [], { signal: controller.signal }));
    const stream = left(0, 2);
    controller.abort();
    expect(await aborted).toMatchObject({ code: StatusCode.CANCELLED, nx: false });
    expect(sentOn).toEqual([[stream, { type: "CANCEL" }]]);
    const refused = await failure(calls.call(PING, []));
    expect([refused.code, handles.length]).toEqual([StatusCode.RESOURCE_EXHAUSTED, 1]);
    expect(calls.receive(2, error(1n))).toBe("handled");
    void calls.call(PING, []).catch(() => {});
    expect(handles).toHaveLength(2);
  });

  it(
    "withdraws a call whose signal's addEventListener throws, sends nothing and frees its max_calls place",
    async () => {
      const { calls, handles, withdrawn, sentOn } = host(1n);
      const thrown = new Error("user code");
      const signal = listening(new AbortController().signal, () => {
        throw thrown;
      });
      await expect(calls.call(PING, [], { signal })).rejects.toBe(thrown);
      expect([withdrawn.length, withdrawn[0] === handles[0], sentOn]).toEqual([1, true, []]);
      void calls.call(PING, []).catch(() => {});
      expect(handles).toHaveLength(2);
    },
  );

  it("keeps CANCELLED with nx when the signal's addEventListener aborts it and then throws", async () => {
    const { calls, handles, withdrawn, sentOn } = host(1n);
    const controller = new AbortController();
    const signal = controller.signal;
    Object.defineProperty(signal, "addEventListener", {
      value: (...args: Parameters<AbortSignal["addEventListener"]>) => {
        EventTarget.prototype.addEventListener.apply(signal, args);
        controller.abort();
        throw new Error("user code");
      },
    });
    const cancelled = await failure(calls.call(PING, [], { signal }));
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, true]);
    expect([withdrawn.length, withdrawn[0] === handles[0], sentOn]).toEqual([1, true, []]);
  });

  it(
    "sends CANCEL when the signal's addEventListener made the CALL leave and then threw, and holds its place to ERROR",
    async () => {
      const { calls, handles, sentOn, left } = host(1n);
      const thrown = new Error("user code");
      const signal = listening(new AbortController().signal, () => {
        left(0, 2);
        throw thrown;
      });
      await expect(calls.call(PING, [], { signal })).rejects.toBe(thrown);
      expect(sentOn).toEqual([[handles[0], { type: "CANCEL" }]]);
      const refused = await failure(calls.call(PING, []));
      expect([refused.code, refused.nx, handles.length]).toEqual([StatusCode.RESOURCE_EXHAUSTED, true, 1]);
      expect(calls.receive(2, error(1n))).toBe("handled");
      void calls.call(PING, []).catch(() => {});
      expect(handles).toHaveLength(2);
    },
  );

  it("sends one CANCEL when the signal's addEventListener aborts after the CALL left and then throws", async () => {
    const { calls, handles, sentOn, left } = host(1n);
    const thrown = new Error("user code");
    const controller = new AbortController();
    const { signal } = controller;
    Object.defineProperty(signal, "addEventListener", {
      value: (...args: Parameters<AbortSignal["addEventListener"]>) => {
        EventTarget.prototype.addEventListener.apply(signal, args);
        left(0, 2);
        controller.abort();
        throw thrown;
      },
    });
    const cancelled = await failure(calls.call(PING, [], { signal }));
    expect([cancelled.code, cancelled.nx]).toEqual([StatusCode.CANCELLED, false]);
    expect(sentOn).toEqual([[handles[0], { type: "CANCEL" }]]);
  });
});
