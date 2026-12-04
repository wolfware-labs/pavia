import { describe, expect, it } from "vitest";
import {
  type Call,
  type CallContext,
  type CallSignature,
  type ContractType,
  decodeData,
  EncodeError,
  encodeData,
  type Frame,
  Handlers,
  type Meta,
  type Notify,
  type NotifyContext,
  type NotifySignature,
  StatusCode,
  StatusError,
} from "../src/index.js";
import { inboundOptions, NOTIFY_ENTRY_BYTES, NOTIFY_META_ENTRY_BYTES } from "../src/inbound.js";
import { call, flush, harness, type Sent } from "./inbound-harness.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const NOTICE: NotifySignature = { method: "chat/system_notice", params: ["string"], types: {} };
const SECRET = "secret path";

function notify(method: string, args: readonly unknown[], params: readonly ContractType[] = ["string"]): Notify {
  return { type: "NOTIFY", method, data: encodeData({ tuple: params }, {}, args, "cbor") };
}

function metaSize(meta: Meta): number {
  let bytes = 0;
  for (const [name, value] of meta) bytes += NOTIFY_META_ENTRY_BYTES + name.length + value.length;
  return bytes;
}

function errorOf(sent: Sent | undefined) {
  expect(sent?.frame.type).toBe("ERROR");
  const frame = sent?.frame as Extract<Frame, { type: "ERROR" }>;
  return { code: Number(frame.code), msg: frame.msg, nx: frame.nx ?? false, meta: frame.meta, data: frame.data };
}

function deferred<T>() {
  let resolve: (value: T) => void = () => {};
  let reject: (error: unknown) => void = () => {};
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

function hostileName(): Error {
  const fail = () => {
    throw new Error("inspected");
  };
  return Object.create(Error.prototype, { name: { get: fail }, message: { get: fail } }) as Error;
}

function hostileProxy(): object {
  return new Proxy(
    {},
    {
      getPrototypeOf: () => {
        throw new Error("inspected");
      },
    },
  );
}

describe("inbound calls", () => {
  it("runs the handler with the decoded arguments and its context, and answers RESULT", async () => {
    const contexts: CallContext[] = [];
    const seen: unknown[] = [];
    const handlers = new Handlers().call(CONFIRM, (args, context) => {
      seen.push(...args);
      contexts.push(context);
      return true;
    });
    const { inbound, sent, state } = harness(handlers);
    const meta = new Map([["trace", "t1"]]);
    expect(inbound.receive(1, call("chat/confirm", ["string"], ["Delete?"], { deadline: 500n, meta }))).toBe("handled");
    state.clock = 200;
    await flush();
    expect(seen).toEqual(["Delete?"]);
    expect([contexts[0]?.meta, contexts[0]?.deadline, contexts[0]?.signal.aborted]).toEqual([meta, 300, false]);
    expect(sent).toEqual([{ stream: 1, frame: { type: "RESULT", data: encodeData("bool", {}, true, "cbor") } }]);
  });

  it("hands the handler its own copy of the CALL's bytes metadata", async () => {
    const message = new Uint8Array(4096).fill(7);
    let context: CallContext | undefined;
    const { inbound } = harness(new Handlers().call(CONFIRM, (_, c) => ((context = c), true)));
    inbound.receive(1, call("chat/confirm", ["string"], ["x"], { meta: new Map([["k", message.subarray(10, 12)]]) }));
    message.fill(0);
    await flush();
    const value = context?.meta?.get("k") as Uint8Array;
    expect([value.buffer.byteLength, [...value]]).toEqual([2, [7, 7]]);
  });

  it("gives no deadline to a handler whose CALL carried none", async () => {
    let context: CallContext | undefined;
    const { inbound } = harness(new Handlers().call(CONFIRM, (_, c) => ((context = c), true)));
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    await flush();
    expect(context?.deadline).toBeUndefined();
  });

  it("answers DEADLINE_EXCEEDED for a call whose deadline passed before its handler started", async () => {
    const deadlines: (number | undefined)[] = [];
    const handlers = new Handlers().call(CONFIRM, (_, context) => (deadlines.push(context.deadline), true));
    const { inbound, sent, state } = harness(handlers, { maxCalls: 1n });
    state.clock = 1000;
    inbound.receive(1, call("chat/confirm", ["string"], ["x"], { deadline: 250n }));
    state.clock = 1250;
    await flush();
    expect(deadlines).toEqual([]);
    expect(sent.map((s) => ({ stream: s.stream, ...errorOf(s) }))).toMatchObject([
      { stream: 1, code: StatusCode.DEADLINE_EXCEEDED, msg: "deadline exceeded", nx: false },
    ]);
    expect(inbound.pollTimeout()).toBeUndefined();
    inbound.receive(3, call("chat/confirm", ["string"], ["x"], { deadline: 250n }));
    state.clock = 1499;
    await flush();
    expect([deadlines, sent.map(({ stream, frame }) => [stream, frame.type])]).toEqual([
      [1],
      [
        [1, "ERROR"],
        [3, "RESULT"],
      ],
    ]);
  });

  it("refuses before dispatch, in spec 8.2's order, with nx", async () => {
    let runs = 0;
    const handlers = new Handlers()
      .call(CONFIRM, () => (runs++, true))
      .notify(NOTICE, () => void runs++);
    const { inbound, sent } = harness(handlers);
    const refused: [Call, number][] = [
      [call("chat/missing", ["string"], ["x"]), StatusCode.UNIMPLEMENTED],
      [call("chat/missing", ["string"], ["x"], { shape: 1n }), StatusCode.UNIMPLEMENTED],
      [call("chat/system_notice", ["string"], ["x"]), StatusCode.INVALID_ARGUMENT],
      [call("chat/confirm", ["string"], ["x"], { shape: 1n }), StatusCode.INVALID_ARGUMENT],
      [call("chat/confirm", ["string", "string"], ["x", "y"]), StatusCode.INVALID_ARGUMENT],
      [call("chat/confirm", ["u8"], [7]), StatusCode.INVALID_ARGUMENT],
      [call("chat/missing", ["string"], ["x"], { deadline: 0n }), StatusCode.UNIMPLEMENTED],
      [call("chat/confirm", ["u8"], [7], { deadline: 0n }), StatusCode.INVALID_ARGUMENT],
      [call("chat/confirm", ["string"], ["x"], { deadline: 0n }), StatusCode.DEADLINE_EXCEEDED],
    ];
    refused.forEach(([frame], index) => expect(inbound.receive(2 * index + 1, frame)).toBe("handled"));
    await flush();
    expect(runs).toBe(0);
    expect(sent.map(({ stream }) => stream)).toEqual([1, 3, 5, 7, 9, 11, 13, 15, 17]);
    expect(sent.map((s) => [errorOf(s).code, errorOf(s).nx])).toEqual(refused.map(([, code]) => [code, true]));
  });

  it("never starts a handler whose CALL has no time left on receipt, and runs one with 1 ms", async () => {
    const deadlines: (number | undefined)[] = [];
    const handlers = new Handlers().call(CONFIRM, (_, context) => (deadlines.push(context.deadline), true));
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, call("chat/confirm", ["string"], ["x"], { deadline: 0n }));
    expect([errorOf(sent[0]).code, errorOf(sent[0]).nx, errorOf(sent[0]).msg]).toEqual([
      StatusCode.DEADLINE_EXCEEDED,
      true,
      "the call arrived with no time left",
    ]);
    inbound.receive(3, call("chat/confirm", ["string"], ["x"], { deadline: 1n }));
    await flush();
    expect([deadlines, sent.map(({ frame }) => frame.type)]).toEqual([[1], ["ERROR", "RESULT"]]);
  });

  it("finds no handler for names an object would inherit", async () => {
    const { inbound, sent } = harness(new Handlers().call(CONFIRM, () => true));
    for (const [index, name] of ["constructor", "__proto__", "toString", "hasOwnProperty"].entries()) {
      inbound.receive(2 * index + 1, call(`chat/${name}`, [], []));
    }
    expect(sent.map((s) => [errorOf(s).code, errorOf(s).nx])).toEqual(
      Array.from({ length: 4 }, () => [StatusCode.UNIMPLEMENTED, true]),
    );
  });

  it("refuses with RESOURCE_EXHAUSTED past HELLO max_calls before reading the method", async () => {
    const pending = deferred<boolean>();
    const { inbound, sent } = harness(new Handlers().call(CONFIRM, () => pending.promise), { maxCalls: 1n });
    inbound.receive(1, call("chat/confirm", ["string"], ["a"]));
    inbound.receive(3, call("chat/missing", [], []));
    expect(sent.map((s) => ({ stream: s.stream, ...errorOf(s) }))).toMatchObject([
      { stream: 3, code: StatusCode.RESOURCE_EXHAUSTED, nx: true },
    ]);
    pending.resolve(true);
    await flush();
    inbound.receive(5, call("chat/confirm", ["string"], ["b"]));
    await flush();
    expect(sent.map(({ stream, frame }) => [stream, frame.type])).toEqual([
      [3, "ERROR"],
      [1, "RESULT"],
      [5, "RESULT"],
    ]);
  });

  it("answers an unexpected throw or rejection with INTERNAL and a generic message", async () => {
    const handlers = new Handlers()
      .call(CONFIRM, () => {
        throw new Error(SECRET);
      })
      .call({ ...CONFIRM, method: "chat/later" }, () => Promise.reject(new TypeError(SECRET)));
    const { inbound, sent, warnings } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(3, call("chat/later", ["string"], ["x"]));
    await flush();
    expect(sent.map((s) => errorOf(s))).toMatchObject([
      { code: StatusCode.INTERNAL, msg: "internal error", nx: false },
      { code: StatusCode.INTERNAL, msg: "internal error", nx: false },
    ]);
    expect(warnings).toEqual(["pavia: CALL chat/confirm failed: Error", "pavia: CALL chat/later failed: TypeError"]);
  });

  it("logs the first 5 failures of a server call method per error class, then one closing line", async () => {
    const handlers = new Handlers().call(CONFIRM, ([prompt]) => {
      throw prompt === "range" ? new RangeError(SECRET) : new Error(SECRET);
    });
    const { inbound, sent, warnings } = harness(handlers);
    const prompts = [...Array.from({ length: 7 }, () => "plain"), "range", "range", "plain"];
    prompts.forEach((prompt, i) => inbound.receive(2 * i + 1, call("chat/confirm", ["string"], [prompt])));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(sent.length).toBe(prompts.length);
    expect(warnings).toEqual([
      ...Array.from({ length: 5 }, () => "pavia: CALL chat/confirm failed: Error"),
      "pavia: CALL chat/confirm failed: Error again; no more of these are logged",
      "pavia: CALL chat/confirm failed: RangeError",
      "pavia: CALL chat/confirm failed: RangeError",
    ]);
  });

  it("remembers at most 100 kinds of server call failure, then logs one fixed line and no more", async () => {
    const handlers = new Handlers().call(CONFIRM, ([prompt]) => {
      const error = new Error(SECRET);
      error.name = String(prompt);
      throw error;
    });
    const { inbound, sent, warnings } = harness(handlers, { maxCalls: 1000n });
    for (let i = 0; i < 150; i++) inbound.receive(2 * i + 1, call("chat/confirm", ["string"], [`E${i}`]));
    inbound.receive(301, call("chat/confirm", ["string"], ["E0"]));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(sent.length).toBe(151);
    const named = Array.from({ length: 100 }, (_, i) => `pavia: CALL chat/confirm failed: E${i}`);
    expect(warnings).toEqual([...named, "pavia: CALL failures of more than 100 kinds; no more are logged"]);
  });

  it("answers the generic INTERNAL for a thrown value that throws on inspection", async () => {
    const rejections: unknown[] = [];
    const listener = (reason: unknown) => void rejections.push(reason);
    process.on("unhandledRejection", listener);
    try {
      const handlers = new Handlers()
        .call(CONFIRM, () => {
          throw hostileName();
        })
        .call({ ...CONFIRM, method: "chat/proxy" }, () => {
          throw hostileProxy();
        });
      const { inbound, sent, warnings } = harness(handlers, { discloseInternalErrors: true });
      inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
      inbound.receive(3, call("chat/proxy", ["string"], ["x"]));
      await flush();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(sent.map((s) => ({ stream: s.stream, ...errorOf(s) }))).toMatchObject([
        { stream: 1, code: StatusCode.INTERNAL, msg: "internal error", nx: false },
        { stream: 3, code: StatusCode.INTERNAL, msg: "internal error", nx: false },
      ]);
      expect(warnings).toEqual(["pavia: CALL chat/confirm failed: object", "pavia: CALL chat/proxy failed: object"]);
      expect(rejections).toEqual([]);
    } finally {
      process.off("unhandledRejection", listener);
    }
  });

  it("sends the exception's text, cut to 1024 bytes on a character boundary, when disclosing", async () => {
    const long = `${"x".repeat(1023)}é and more`;
    const handlers = new Handlers()
      .call(CONFIRM, () => {
        throw new Error(SECRET);
      })
      .call({ ...CONFIRM, method: "chat/long" }, () => {
        throw new Error(long);
      })
      .call({ ...CONFIRM, method: "chat/odd" }, () => {
        throw "plain text";
      });
    const { inbound, sent } = harness(handlers, { discloseInternalErrors: true });
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(3, call("chat/long", ["string"], ["x"]));
    inbound.receive(5, call("chat/odd", ["string"], ["x"]));
    await flush();
    expect(sent.map((s) => errorOf(s).msg)).toEqual([SECRET, "x".repeat(1023), "plain text"]);
  });

  it("sends a thrown StatusError as given, without nx, with its detail in the method's error type", async () => {
    const signature: CallSignature = { ...CONFIRM, error: "string" };
    const meta = new Map([["retry-in", "5"]]);
    const handlers = new Handlers()
      .call(signature, () => {
        throw new StatusError(StatusCode.PERMISSION_DENIED, "no", { detail: "banned", nx: true, meta });
      })
      .call({ ...CONFIRM, method: "chat/ok" }, () => Promise.reject(new StatusError(StatusCode.OK, "fine")));
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(3, call("chat/ok", ["string"], ["x"]));
    await flush();
    const [denied, ok] = sent.map((s) => errorOf(s));
    const fields = [denied?.code, denied?.msg, denied?.nx, denied?.meta];
    expect(fields).toEqual([StatusCode.PERMISSION_DENIED, "no", false, meta]);
    expect(decodeData("string", {}, denied?.data ?? new Uint8Array(), "cbor")).toBe("banned");
    expect([ok?.code, ok?.msg]).toEqual([StatusCode.INTERNAL, "fine"]);
  });

  it("answers INTERNAL for a detail it cannot send and a value that does not encode", async () => {
    const handlers = new Handlers()
      .call(CONFIRM, () => {
        throw new StatusError(StatusCode.NOT_FOUND, "gone", { detail: "x" });
      })
      .call({ ...CONFIRM, method: "chat/typed", error: "u8" }, () => {
        throw new StatusError(StatusCode.NOT_FOUND, "gone", { detail: "x" });
      })
      .call({ ...CONFIRM, method: "chat/value" }, () => "not a bool");
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(3, call("chat/typed", ["string"], ["x"]));
    inbound.receive(5, call("chat/value", ["string"], ["x"]));
    await flush();
    expect(sent.map((s) => [errorOf(s).code, errorOf(s).msg, errorOf(s).data.length])).toEqual(
      Array.from({ length: 3 }, () => [StatusCode.INTERNAL, "internal error", 0]),
    );
  });

  it("answers INTERNAL on a json session for an any result holding bytes", async () => {
    const signature: CallSignature = { method: "chat/blob", params: ["string"], returns: "any", types: {} };
    const handlers = new Handlers().call(signature, () => ({ kind: "bytes", value: new Uint8Array([1]) }));
    const { inbound, sent } = harness(handlers, {}, "json");
    const data = encodeData({ tuple: ["string"] }, {}, ["x"], "json");
    inbound.receive(1, call("chat/blob", ["string"], ["x"], { data }));
    await flush();
    expect(sent.map((s) => [s.stream, errorOf(s).code, errorOf(s).msg, errorOf(s).data.length])).toEqual([
      [1, StatusCode.INTERNAL, "internal error", 0],
    ]);
  });

  it("answers RESULT null for a unit result, or an alias chain to unit, that the handler left undefined", async () => {
    const unit: CallSignature = { method: "chat/leave", params: ["string"], returns: "unit", types: {} };
    const done: CallSignature = {
      ...unit,
      method: "chat/done",
      returns: { ref: "Done" },
      types: { Done: { alias: { ref: "Unit2" } }, Unit2: { alias: "unit" } },
    };
    const handlers = new Handlers()
      .call(unit, () => {})
      .call(done, () => undefined)
      .call({ ...unit, method: "chat/later" }, () => Promise.resolve());
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("chat/leave", ["string"], ["x"]));
    inbound.receive(3, call("chat/done", ["string"], ["x"]));
    inbound.receive(5, call("chat/later", ["string"], ["x"]));
    await flush();
    const result = { type: "RESULT", data: encodeData("unit", {}, null, "cbor") };
    expect(sent).toEqual([
      { stream: 1, frame: result },
      { stream: 3, frame: result },
      { stream: 5, frame: result },
    ]);
  });

  it("answers INTERNAL for undefined from a non-unit result, and for a unit result of another value", async () => {
    const handlers = new Handlers()
      .call(CONFIRM, () => undefined)
      .call({ ...CONFIRM, method: "chat/leave", returns: "unit" }, () => 0);
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(3, call("chat/leave", ["string"], ["x"]));
    await flush();
    expect(sent.map((s) => [s.stream, errorOf(s).code, errorOf(s).msg])).toEqual([
      [1, StatusCode.INTERNAL, "internal error"],
      [3, StatusCode.INTERNAL, "internal error"],
    ]);
  });

  it("answers RESOURCE_EXHAUSTED, without nx, for an answer the session refuses as too large", async () => {
    const { inbound, sent, state } = harness(new Handlers().call(CONFIRM, () => true));
    state.refuse = (frame) => (frame.type === "RESULT" ? new EncodeError("frame_too_large") : undefined);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    await flush();
    expect(sent.map((s) => ({ stream: s.stream, ...errorOf(s) }))).toMatchObject([
      { stream: 1, code: StatusCode.RESOURCE_EXHAUSTED, nx: false },
    ]);
  });

  it("aborts the signal on CANCEL and answers CANCELLED once the handler settles, whatever it returned", async () => {
    const pending = deferred<boolean>();
    let signal: AbortSignal | undefined;
    const handlers = new Handlers().call(CONFIRM, (_, context) => ((signal = context.signal), pending.promise));
    const { inbound, sent } = harness(handlers, { maxCalls: 1n });
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    await flush();
    expect(inbound.receive(1, { type: "CANCEL" })).toBe("handled");
    expect(signal?.aborted).toBe(true);
    expect(signal?.reason).toBeInstanceOf(StatusError);
    expect((signal?.reason as StatusError).code).toBe(StatusCode.CANCELLED);
    expect(inbound.receive(1, { type: "CANCEL" })).toBe("handled");
    inbound.receive(3, call("chat/confirm", ["string"], ["y"]));
    expect(sent.map((s) => [s.stream, errorOf(s).code])).toEqual([[3, StatusCode.RESOURCE_EXHAUSTED]]);
    pending.resolve(true);
    await flush();
    expect(sent.slice(1).map((s) => ({ stream: s.stream, ...errorOf(s) }))).toMatchObject([
      { stream: 1, code: StatusCode.CANCELLED, msg: "cancelled", nx: false },
    ]);
    expect(inbound.receive(1, { type: "CANCEL" })).toBe("ignored");
  });

  it("never runs a handler whose call was cancelled before it started", async () => {
    let runs = 0;
    const { inbound, sent } = harness(new Handlers().call(CONFIRM, () => (runs++, true)));
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    inbound.receive(1, { type: "CANCEL" });
    await flush();
    expect(runs).toBe(0);
    expect(sent.map((s) => [s.stream, errorOf(s).code])).toEqual([[1, StatusCode.CANCELLED]]);
  });

  it("aborts at the CALL's deadline and answers DEADLINE_EXCEEDED once the handler settles", async () => {
    let signal: AbortSignal | undefined;
    const handlers = new Handlers().call(CONFIRM, (_, context) => {
      signal = context.signal;
      return new Promise((_, reject) => context.signal.addEventListener("abort", () => reject(context.signal.reason)));
    });
    const { inbound, sent, state } = harness(handlers);
    state.clock = 1000;
    inbound.receive(1, call("chat/confirm", ["string"], ["x"], { deadline: 250n }));
    await flush();
    expect(inbound.pollTimeout()).toBe(1250);
    inbound.expire(1249);
    expect(signal?.aborted).toBe(false);
    inbound.expire(1250);
    expect([signal?.aborted, (signal?.reason as StatusError).code, inbound.pollTimeout()]).toEqual([
      true,
      StatusCode.DEADLINE_EXCEEDED,
      undefined,
    ]);
    await flush();
    const answered = sent.map((s) => [errorOf(s).code, errorOf(s).msg]);
    expect(answered).toEqual([[StatusCode.DEADLINE_EXCEEDED, "deadline exceeded"]]);
  });

  it("follows spec 6.1 on server streams", async () => {
    const pending = deferred<boolean>();
    const { inbound } = harness(new Handlers().call(CONFIRM, () => pending.promise));
    expect(inbound.receive(3, call("chat/confirm", ["string"], ["x"]))).toBe("handled");
    expect(inbound.receive(1, call("chat/confirm", ["string"], ["x"]))).toBe("protocol_error");
    expect(inbound.receive(3, call("chat/confirm", ["string"], ["x"]))).toBe("protocol_error");
    expect(inbound.receive(1, { type: "CANCEL" })).toBe("ignored");
    expect(inbound.receive(5, { type: "CANCEL" })).toBe("protocol_error");
    expect(inbound.receive(3, { type: "CREDIT", credit: 10n })).toBe("ignored");
    for (const frame of [
      { type: "RESULT", data: new Uint8Array() },
      { type: "ERROR", code: 1n, msg: "x", data: new Uint8Array() },
      { type: "ITEM", data: new Uint8Array() },
      { type: "END" },
    ] as Frame[]) {
      expect(inbound.receive(3, frame), frame.type).toBe("protocol_error");
    }
  });

  it("aborts every running handler when the session ends, and sends nothing after", async () => {
    const pending = deferred<boolean>();
    let signal: AbortSignal | undefined;
    const handlers = new Handlers().call(CONFIRM, (_, context) => ((signal = context.signal), pending.promise));
    const { inbound, sent, state } = harness(handlers);
    inbound.receive(1, call("chat/confirm", ["string"], ["x"]));
    await flush();
    state.ended = true;
    inbound.end();
    expect([signal?.aborted, (signal?.reason as StatusError).code]).toEqual([true, StatusCode.UNAVAILABLE]);
    pending.resolve(true);
    await flush();
    expect(sent).toEqual([]);
  });
});

describe("inbound notifications", () => {
  it("runs the handler with the decoded arguments and metadata, and sends nothing", async () => {
    const seen: [readonly unknown[], NotifyContext][] = [];
    const handlers = new Handlers().notify(NOTICE, (args, context) => void seen.push([args, context]));
    const { inbound, sent } = harness(handlers);
    const meta = new Map([["trace", "t1"]]);
    expect(inbound.notify({ ...notify("chat/system_notice", ["at 18:00"]), meta })).toBe("handled");
    await flush();
    expect(seen).toEqual([[["at 18:00"], { meta }]]);
    expect(sent).toEqual([]);
  });

  it("warns, with the method and the error class but never the payload, and goes on", async () => {
    const handlers = new Handlers()
      .call(CONFIRM, () => true)
      .notify(NOTICE, ([text]) => {
        if (text === "throw") throw new Error(SECRET);
        if (text === "reject") return Promise.reject(new RangeError(SECRET));
        return undefined;
      });
    const { inbound, sent, warnings } = harness(handlers);
    expect(inbound.notify(notify("chat/missing", [SECRET]))).toBe("ignored");
    expect(inbound.notify(notify("chat/confirm", [SECRET]))).toBe("ignored");
    expect(inbound.notify(notify("chat/constructor", [SECRET]))).toBe("ignored");
    inbound.notify(notify("chat/system_notice", [7], ["u8"]));
    inbound.notify(notify("chat/system_notice", ["throw"]));
    inbound.notify(notify("chat/system_notice", ["reject"]));
    await flush();
    expect(warnings).toEqual([
      'pavia: NOTIFY to unknown method "chat/missing"',
      'pavia: NOTIFY to unknown method "chat/confirm"',
      'pavia: NOTIFY to unknown method "chat/constructor"',
      "pavia: NOTIFY chat/system_notice failed: DataError",
      "pavia: NOTIFY chat/system_notice failed: Error",
      "pavia: NOTIFY chat/system_notice failed: RangeError",
    ]);
    expect(sent).toEqual([]);
  });

  it("logs a fixed text, never the name, for a NOTIFY to a name outside the grammar or too long", () => {
    const long = `chat/${"a".repeat(256)}`;
    for (const method of [long, "chat/bad name", "chat/sys\u001b[2Jtem", `${"s".repeat(256)}/x`]) {
      const { inbound, warnings } = harness(new Handlers().notify(NOTICE, () => {}));
      expect(inbound.notify(notify(method, ["x"])), method).toBe("ignored");
      expect(warnings, method).toEqual(["pavia: a NOTIFY to a method name outside the grammar"]);
    }
    const { inbound, warnings } = harness(new Handlers());
    inbound.notify(notify(`chat/${"a".repeat(255)}`, ["x"]));
    expect(warnings).toEqual([`pavia: NOTIFY to unknown method "chat/${"a".repeat(255)}"`]);
  });

  it("logs each unknown method name once per connection", () => {
    const { inbound, warnings } = harness(new Handlers());
    const methods = ["chat/missing", "chat/missing", "chat/bad name", "chat/other", "chat/bad-name", "chat/missing"];
    for (const method of methods) inbound.notify(notify(method, ["x"]));
    expect(warnings).toEqual([
      'pavia: NOTIFY to unknown method "chat/missing"',
      "pavia: a NOTIFY to a method name outside the grammar",
      'pavia: NOTIFY to unknown method "chat/other"',
    ]);
  });

  it("remembers at most 100 unknown names, then logs one fixed line and no more", () => {
    const { inbound, warnings } = harness(new Handlers());
    for (let i = 0; i < 150; i++) inbound.notify(notify(`chat/m${i}`, ["x"]));
    inbound.notify(notify("chat/bad name", ["x"]));
    inbound.notify(notify("chat/m0", ["x"]));
    expect(warnings.length).toBe(101);
    const named = Array.from({ length: 100 }, (_, i) => `pavia: NOTIFY to unknown method "chat/m${i}"`);
    expect(warnings.slice(0, 100)).toEqual(named);
    expect(warnings[100]).toBe("pavia: NOTIFYs to more than 100 unknown methods; no more are logged");
  });

  it("logs the first 5 failures of a method per error class, then one line saying no more are logged", async () => {
    const handlers = new Handlers().notify(NOTICE, ([text]) => {
      throw text === "range" ? new RangeError(SECRET) : new Error(SECRET);
    });
    const { inbound, warnings } = harness(handlers);
    const texts = [...Array.from({ length: 7 }, () => "plain"), "range", "range", "plain"];
    for (const text of texts) inbound.notify(notify("chat/system_notice", [text]));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(warnings).toEqual([
      ...Array.from({ length: 5 }, () => "pavia: NOTIFY chat/system_notice failed: Error"),
      "pavia: NOTIFY chat/system_notice failed: Error again; no more of these are logged",
      "pavia: NOTIFY chat/system_notice failed: RangeError",
      "pavia: NOTIFY chat/system_notice failed: RangeError",
    ]);
  });

  it("remembers at most 100 kinds of NOTIFY failure, then logs one fixed line and no more", async () => {
    const handlers = new Handlers().notify(NOTICE, ([text]) => {
      const error = new Error(SECRET);
      error.name = String(text);
      throw error;
    });
    const { inbound, warnings } = harness(handlers);
    for (let i = 0; i < 150; i++) inbound.notify(notify("chat/system_notice", [`E${i}`]));
    inbound.notify(notify("chat/system_notice", ["E0"]));
    await new Promise((resolve) => setTimeout(resolve, 0));
    const named = Array.from({ length: 100 }, (_, i) => `pavia: NOTIFY chat/system_notice failed: E${i}`);
    expect(warnings).toEqual([...named, "pavia: NOTIFY failures of more than 100 kinds; no more are logged"]);
  });

  it("goes on past a thrown value that throws on inspection, with no unhandled rejection", async () => {
    const rejections: unknown[] = [];
    const listener = (reason: unknown) => void rejections.push(reason);
    process.on("unhandledRejection", listener);
    try {
      const seen: unknown[] = [];
      const handlers = new Handlers().notify(NOTICE, ([text]) => {
        if (text === "name") throw hostileName();
        if (text === "proxy") return Promise.reject(hostileProxy());
        seen.push(text);
        return undefined;
      });
      const { inbound, warnings } = harness(handlers);
      for (const text of ["name", "proxy", "after"]) inbound.notify(notify("chat/system_notice", [text]));
      await flush();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(warnings).toEqual([
        "pavia: NOTIFY chat/system_notice failed: object",
        "pavia: NOTIFY chat/system_notice failed: object",
      ]);
      expect([seen, rejections]).toEqual([["after"], []]);
    } finally {
      process.off("unhandledRejection", listener);
    }
  });

  it("starts the next handler only after the previous one's promise settled", async () => {
    const log: string[] = [];
    const first = deferred<void>();
    const handlers = new Handlers().notify(NOTICE, ([text]) => {
      log.push(`start ${String(text)}`);
      return text === "one" ? first.promise.then(() => void log.push("settle one")) : undefined;
    });
    const { inbound } = harness(handlers);
    inbound.notify(notify("chat/system_notice", ["one"]));
    inbound.notify(notify("chat/system_notice", ["two"]));
    await flush();
    expect(log).toEqual(["start one"]);
    first.resolve();
    await flush();
    expect(log).toEqual(["start one", "settle one", "start two"]);
  });

  it("refuses a NOTIFY past the count bound only while a handler runs", async () => {
    const never = new Promise<void>(() => {});
    const handlers = new Handlers().notify(NOTICE, () => never);
    const byCount = harness(handlers, { maxPendingNotifications: 2 });
    const send = (text: string) => byCount.inbound.notify(notify("chat/system_notice", [text]));
    expect(["a", "b", "c"].map(send)).toEqual(["handled", "handled", "handled"]);
    await flush();
    expect(["d", "e"].map(send)).toEqual(["limit_exceeded", "limit_exceeded"]);

    const fresh = harness(handlers, { maxPendingNotifications: 2 });
    fresh.inbound.notify(notify("chat/system_notice", ["a"]));
    await flush();
    const results = ["b", "c", "d"].map((text) => fresh.inbound.notify(notify("chat/system_notice", [text])));
    expect(results).toEqual(["handled", "handled", "limit_exceeded"]);
  });

  it("does not count the notifications a burst queues before any handler started", async () => {
    let runs = 0;
    const { inbound } = harness(new Handlers().notify(NOTICE, () => void runs++), { maxPendingNotifications: 2 });
    const results = Array.from({ length: 5 }, () => inbound.notify(notify("chat/system_notice", ["x"])));
    expect(results).toEqual(Array.from({ length: 5 }, () => "handled"));
    await flush();
    await flush();
    expect([runs, inbound.pendingNotifyBytes]).toEqual([5, 0]);
  });

  it("refuses a NOTIFY past the byte bound, holding at most that many bytes", () => {
    const handlers = new Handlers().notify(NOTICE, () => new Promise<void>(() => {}));
    const frame = notify("chat/system_notice", ["x".repeat(100)]);
    const size = NOTIFY_ENTRY_BYTES + frame.method.length + frame.data.length;
    const byBytes = harness(handlers, { maxPendingNotifyBytes: 2 * size });
    const results: string[] = [];
    const sizes: number[] = [];
    for (let i = 0; i < 3; i++) {
      results.push(byBytes.inbound.notify(frame));
      sizes.push(byBytes.inbound.pendingNotifyBytes);
    }
    expect(results).toEqual(["handled", "handled", "limit_exceeded"]);
    expect(sizes).toEqual([size, 2 * size, 2 * size]);
  });

  it("drains a burst of 50000 notifications", async () => {
    let runs = 0;
    const handlers = new Handlers().notify(NOTICE, () => void runs++);
    const { inbound } = harness(handlers, { maxPendingNotifyBytes: 64 << 20 });
    const frame = notify("chat/system_notice", ["x"]);
    for (let i = 0; i < 50_000; i++) inbound.notify(frame);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect([runs, inbound.pendingNotifyBytes]).toEqual([50_000, 0]);
  }, 60_000);

  it("counts 256 bytes per waiting NOTIFY on top of its method and data", () => {
    const frame = notify("chat/system_notice", ["x"]);
    const entry = 256 + frame.method.length + frame.data.length;
    const bound = 4 << 20;
    const fits = Math.floor(bound / entry);
    const { inbound } = harness(new Handlers().notify(NOTICE, () => {}), { maxPendingNotifyBytes: bound });
    const results = Array.from({ length: fits + 1 }, () => inbound.notify(frame));
    expect([results.lastIndexOf("handled"), results.at(-1), inbound.pendingNotifyBytes]).toEqual([
      fits - 1,
      "limit_exceeded",
      fits * entry,
    ]);
  });

  it("admits one NOTIFY of any counted size behind a stuck handler, and refuses a second past the bound", async () => {
    const bound = (1 << 20) + NOTIFY_ENTRY_BYTES;
    const handlers = new Handlers().notify(NOTICE, () => new Promise<void>(() => {}));
    const { inbound } = harness(handlers, { maxPendingNotifyBytes: bound });
    inbound.notify(notify("chat/system_notice", ["first"]));
    await flush();
    const name = (i: number) => `m${i}`;
    const meta = new Map<string, string | Uint8Array>(Array.from({ length: 3000 }, (_, i) => [name(i), ""]));
    const big: Notify = { ...notify("chat/system_notice", ["x".repeat((1 << 20) - (1 << 14))]), meta };
    const counted = NOTIFY_ENTRY_BYTES + big.method.length + big.data.length + metaSize(meta);
    expect(counted).toBeGreaterThan(bound);
    const before = inbound.pendingNotifyBytes;
    expect([before, inbound.notify(big), inbound.pendingNotifyBytes]).toEqual([0, "handled", counted]);
    expect(inbound.notify(big)).toBe("limit_exceeded");
    expect(inbound.notify(notify("chat/system_notice", ["x"]))).toBe("limit_exceeded");
  });

  it("keeps its own copy of a queued NOTIFY's data", async () => {
    const seen: unknown[] = [];
    const { inbound } = harness(new Handlers().notify(NOTICE, ([text]) => void seen.push(text)));
    const frame = notify("chat/system_notice", ["abc"]);
    inbound.notify(frame);
    frame.data.fill(0);
    await flush();
    expect(seen).toEqual(["abc"]);
  });

  it("keeps its own copy of a queued NOTIFY's bytes metadata", async () => {
    const message = new Uint8Array(4096).fill(7);
    const metas: (Meta | undefined)[] = [];
    const { inbound } = harness(new Handlers().notify(NOTICE, (_, context) => void metas.push(context.meta)));
    inbound.notify({ ...notify("chat/system_notice", ["abc"]), meta: new Map([["k", message.subarray(10, 12)]]) });
    message.fill(0);
    await flush();
    const value = metas[0]?.get("k") as Uint8Array;
    expect([value.buffer.byteLength, [...value]]).toEqual([2, [7, 7]]);
  });

  it("counts a waiting NOTIFY's metadata names and values in its bytes", () => {
    const { inbound } = harness(new Handlers().notify(NOTICE, () => new Promise<void>(() => {})));
    const frame = notify("chat/system_notice", ["x"]);
    const meta = new Map<string, string | Uint8Array>([
      ["k", new Uint8Array([1, 2])],
      ["trace", "é€😀"],
    ]);
    inbound.notify({ ...frame, meta });
    const metaBytes = 1 + 2 + 5 + (2 + 3 + 4) + 2 * NOTIFY_META_ENTRY_BYTES;
    expect(inbound.pendingNotifyBytes).toBe(NOTIFY_ENTRY_BYTES + frame.method.length + frame.data.length + metaBytes);
  });

  it("counts 64 bytes per metadata entry of a waiting NOTIFY on top of its names and values", () => {
    const letters = "abcdefghijklmnopqrstuvwxyz";
    const name = (i: number) => letters.charAt(i % 26) + letters.charAt(Math.floor(i / 26) % 26) + String(i % 10);
    const names = Array.from({ length: 3000 }, (_, i) => name(i));
    const meta = new Map<string, string | Uint8Array>(names.map((name) => [name, ""]));
    const frame: Notify = { ...notify("chat/system_notice", ["x"]), meta };
    const entry = 256 + frame.method.length + frame.data.length + 3000 * (3 + 64);
    const bound = 4 << 20;
    const fits = Math.floor(bound / entry);
    const handlers = new Handlers().notify(NOTICE, () => new Promise<void>(() => {}));
    const { inbound } = harness(handlers, { maxPendingNotifyBytes: bound });
    const results = Array.from({ length: fits + 1 }, () => inbound.notify(frame));
    expect([meta.size, fits]).toEqual([3000, 20]);
    expect([results.lastIndexOf("handled"), results.at(-1), inbound.pendingNotifyBytes]).toEqual([
      fits - 1,
      "limit_exceeded",
      fits * entry,
    ]);
  });

  it("drops the queue and runs nothing more once the session ended", async () => {
    const first = deferred<void>();
    let runs = 0;
    const { inbound } = harness(new Handlers().notify(NOTICE, () => (runs++, first.promise)));
    inbound.notify(notify("chat/system_notice", ["a"]));
    inbound.notify(notify("chat/system_notice", ["b"]));
    await flush();
    inbound.end();
    first.resolve();
    await flush();
    expect([runs, inbound.pendingNotifyBytes, inbound.notify(notify("chat/system_notice", ["c"]))]).toEqual([
      1,
      0,
      "ignored",
    ]);
  });
});

describe("inbound options", () => {
  it("defaults to HELLO max_calls 100, 1000 pending notifications and 4 MiB", () => {
    const options = inboundOptions({}, undefined);
    expect([options.maxCalls, options.maxPendingNotifications, options.maxPendingNotifyBytes]).toEqual([
      100n,
      1000,
      4 << 20,
    ]);
    expect([options.methods.size, options.discloseInternalErrors]).toEqual([0, false]);
  });

  it("reads max_calls from the limits HELLO sends and copies the registry", () => {
    const handlers = new Handlers().call(CONFIRM, () => true);
    const options = inboundOptions({ handlers, discloseInternalErrors: true }, { maxCalls: 3n });
    handlers.notify(NOTICE, () => {});
    expect([options.maxCalls, options.methods.size, options.discloseInternalErrors]).toEqual([3n, 1, true]);
  });

  it("refuses a count or a byte bound that is not a positive integer", () => {
    for (const maxPendingNotifications of [0, 1.5, -1, Number.NaN]) {
      expect(() => inboundOptions({ maxPendingNotifications }, undefined)).toThrow(RangeError);
    }
    for (const maxPendingNotifyBytes of [0, 1.5, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(() => inboundOptions({ maxPendingNotifyBytes }, undefined), String(maxPendingNotifyBytes)).toThrow(
        new RangeError(`maxPendingNotifyBytes ${maxPendingNotifyBytes} is not a positive integer`),
      );
    }
    expect(inboundOptions({ maxPendingNotifyBytes: 1 }, { maxFrame: 2n << 20n }).maxPendingNotifyBytes).toBe(1);
  });

  it("keeps the default byte bound at 4 MiB whatever the local max_frame", () => {
    expect(inboundOptions({}, { maxFrame: 8n << 20n }).maxPendingNotifyBytes).toBe(4 << 20);
    expect(inboundOptions({}, { maxFrame: 1n << 60n }).maxPendingNotifyBytes).toBe(4 << 20);
  });

  it("admits one waiting NOTIFY under a byte bound of 1 and refuses the second", async () => {
    const handlers = new Handlers().notify(NOTICE, () => new Promise<void>(() => {}));
    const { inbound } = harness(handlers, inboundOptions({ handlers, maxPendingNotifyBytes: 1 }, undefined));
    const frame = notify("chat/system_notice", ["x"]);
    inbound.notify(frame);
    await flush();
    expect([inbound.notify(frame), inbound.notify(frame)]).toEqual(["handled", "limit_exceeded"]);
  });
});
