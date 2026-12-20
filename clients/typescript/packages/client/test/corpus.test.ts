import { afterEach, beforeEach, describe, expect, expectTypeOf, it, vi } from "vitest";
import { type CallContext, type CborItem, type NotifyContext, StatusCode, StatusError } from "../src/index.js";
import { type Handlers } from "../src/generated/index.js";
import { decodeData, encodeData, type Frame } from "../src/wire/index.js";
import {
  type Holder,
  type HolderInput,
  type Shapes,
  type ShapesInput,
  type Status,
  type StatusInput,
  _2faClient,
  type _2faHandlers,
  _2faRelayError,
  _2faUploadError,
  _2faWatchError,
  register_2faHandlers,
  registerPromptsHandlers,
} from "./generated/corpus.js";
import { establishedStreaming, FakeSocket } from "./fake-socket.js";
import { call, flush, harness } from "./inbound-harness.js";
import { failure } from "./support.js";

type CatchAll = { kind: "Unknown"; name: string };

describe("the generated corpus", () => {
  it("takes what a client sends in the input form, which has no catch-all", () => {
    expectTypeOf<Parameters<_2faClient["verify"]>[1]>().toEqualTypeOf<StatusInput>();
    expectTypeOf<Parameters<_2faClient["tell"]>[0]>().toEqualTypeOf<StatusInput>();
    expectTypeOf<Parameters<_2faClient["upload"]>[0]>().toEqualTypeOf<AsyncIterable<StatusInput>>();
    expectTypeOf<Parameters<_2faClient["watch"]>[0]>().toEqualTypeOf<HolderInput>();
    expectTypeOf<Parameters<_2faClient["relay"]>[0]>().toEqualTypeOf<AsyncIterable<ShapesInput>>();
    expectTypeOf<CatchAll>().not.toExtend<StatusInput>();
    expectTypeOf<Status>().not.toExtend<StatusInput>();
    expectTypeOf<Holder>().not.toExtend<HolderInput>();
  });

  it("gives what a client receives in the decoded form, catch-all included", () => {
    expectTypeOf<ReturnType<_2faClient["verify"]>>().toEqualTypeOf<Promise<Holder>>();
    expectTypeOf<ReturnType<_2faClient["watch"]>>().toEqualTypeOf<AsyncIterable<Status>>();
    expectTypeOf<ReturnType<_2faClient["upload"]>>().toEqualTypeOf<Promise<Status>>();
    expectTypeOf<ReturnType<_2faClient["relay"]>>().toEqualTypeOf<AsyncIterable<Shapes>>();
    expectTypeOf<CatchAll>().toExtend<Status>();
    expectTypeOf<Parameters<_2faHandlers["new"]>[0]>().toEqualTypeOf<Status>();
    expectTypeOf<Parameters<_2faHandlers["get"]>[0]>().toEqualTypeOf<Holder>();
  });

  it("types the streaming handlers: items decoded, values and results in the input form, returned synchronously", () => {
    expectTypeOf<Parameters<_2faHandlers["feed"]>[0]>().toEqualTypeOf<AsyncIterable<Status>>();
    expectTypeOf<Parameters<_2faHandlers["collect"]>[0]>().toEqualTypeOf<AsyncIterable<Status>>();
    expectTypeOf<Parameters<_2faHandlers["tail"]>[0]>().toEqualTypeOf<Holder>();
    expectTypeOf<ReturnType<_2faHandlers["tail"]>>().toEqualTypeOf<AsyncIterable<StatusInput> | Iterable<StatusInput>>();
    expectTypeOf<ReturnType<_2faHandlers["feed"]>>().toEqualTypeOf<AsyncIterable<StatusInput> | Iterable<StatusInput>>();
    expectTypeOf<ReturnType<_2faHandlers["collect"]>>().toEqualTypeOf<void | Promise<void>>();
    expectTypeOf<Parameters<_2faHandlers["tail"]>[1]>().toEqualTypeOf<CallContext>();
    expectTypeOf<Parameters<_2faHandlers["feed"]>[1]>().toEqualTypeOf<CallContext>();
    expectTypeOf<Parameters<_2faHandlers["collect"]>[1]>().toEqualTypeOf<CallContext>();
    // @ts-expect-error a streaming handler returns its iterable synchronously, not a promise of it
    const promised: _2faHandlers["tail"] = async () => [] as StatusInput[];
    // @ts-expect-error the values are in the input form, which has no catch-all
    const catchAll: _2faHandlers["tail"] = () => [{ kind: "Unknown", name: "x" } satisfies CatchAll];
    expect([typeof promised, typeof catchAll]).toEqual(["function", "function"]);
  });

  it("passes each handler its context last", () => {
    expectTypeOf<Parameters<_2faHandlers["new"]>[1]>().toEqualTypeOf<CallContext>();
    expectTypeOf<Parameters<_2faHandlers["get"]>[1]>().toEqualTypeOf<NotifyContext>();
    expectTypeOf<Parameters<_2faHandlers["delete"]>>().toEqualTypeOf<[context: NotifyContext]>();
  });
});

describe("the generated server-stream proxy of the corpus", () => {
  const variants = [{ name: "Idle" }, { name: "Busy", type: "u8" as const }];
  const STATUS = { Status: { enum: { variants, open: true } } };

  beforeEach(() => {
    vi.useFakeTimers();
    FakeSocket.last = undefined;
    FakeSocket.count = 0;
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("rethrows an ERROR from the iterator as the method's class, its detail decoded, after the items", async () => {
    const { connection, ws } = await establishedStreaming();
    const holder: HolderInput = { status: { kind: "Idle" }, new: 1, class: "a", default: false };
    const items = new _2faClient(connection).watch(holder)[Symbol.asyncIterator]();
    const first = items.next();
    const status = (value: unknown) => encodeData({ ref: "Status" }, STATUS, value, "cbor");
    ws.receive({ type: "ITEM", data: status({ kind: "Busy", value: 3 }) }, 2);
    ws.receive({ type: "ERROR", code: 9n, msg: "held", data: status({ kind: "Idle" }) }, 2);
    await expect(first).resolves.toEqual({ done: false, value: { kind: "Busy", value: 3 } });
    const error = await failure(items.next());
    expect(error).toBeInstanceOf(_2faWatchError);
    expect(error).toBeInstanceOf(StatusError);
    const failed = error as _2faWatchError;
    expect([failed.name, failed.code, failed.message, failed.detail, failed.nx]).toEqual([
      "_2faWatchError",
      StatusCode.FAILED_PRECONDITION,
      "held",
      { kind: "Idle" },
      false,
    ]);
    await expect(items.next()).resolves.toEqual({ done: true, value: undefined });
  });

  it("cancels the call when the reader leaves the generated iterator early", async () => {
    const { connection, ws } = await establishedStreaming();
    const holder: HolderInput = { status: { kind: "Idle" }, new: 1, class: "a", default: false };
    const items = new _2faClient(connection).watch(holder)[Symbol.asyncIterator]();
    const first = items.next();
    ws.receive({ type: "ITEM", data: encodeData({ ref: "Status" }, STATUS, { kind: "Idle" }, "cbor") }, 2);
    await first;
    await expect(items.return?.()).resolves.toEqual({ done: true, value: undefined });
    await vi.advanceTimersByTimeAsync(0);
    const cancels = ws.sentOn.filter(({ frame }) => frame.type === "CANCEL");
    expect(cancels).toEqual([{ stream: 2, frame: { type: "CANCEL" } }]);
  });

  it("cancels the call at once on return() while a next() of the generated iterator waits", async () => {
    const { connection, ws } = await establishedStreaming();
    const holder: HolderInput = { status: { kind: "Idle" }, new: 1, class: "a", default: false };
    const items = new _2faClient(connection).watch(holder)[Symbol.asyncIterator]();
    const pending = items.next();
    await vi.advanceTimersByTimeAsync(0);
    const returned = items.return?.();
    await vi.advanceTimersByTimeAsync(0);
    const sent = ws.sentOn.filter(({ stream }) => stream === 2).map(({ frame }) => frame.type);
    expect(sent).toEqual(["CALL", "CANCEL"]);
    await expect(returned).resolves.toEqual({ done: true, value: undefined });
    await expect(pending).resolves.toEqual({ done: true, value: undefined });
  });
});

describe("the generated client-stream and bidi proxies of the corpus", () => {
  const STATUS = {
    Status: { enum: { variants: [{ name: "Idle" }, { name: "Busy", type: "u8" as const }], open: true } },
  };
  const status = (value: unknown) => encodeData({ ref: "Status" }, STATUS, value, "cbor");

  beforeEach(() => {
    vi.useFakeTimers();
    FakeSocket.last = undefined;
    FakeSocket.count = 0;
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("types the error classes of the two shapes as StatusError with the method's detail", () => {
    expectTypeOf<_2faUploadError>().toExtend<StatusError>();
    expectTypeOf<_2faRelayError>().toExtend<StatusError>();
    expectTypeOf<_2faUploadError["detail"]>().toEqualTypeOf<Status | undefined>();
    expectTypeOf<_2faRelayError["detail"]>().toEqualTypeOf<Status | undefined>();
  });

  it("rethrows an ERROR to a client stream as the method's class, its detail decoded", async () => {
    const { connection, ws } = await establishedStreaming();
    async function* none(): AsyncIterable<StatusInput> {}
    const uploaded = new _2faClient(connection).upload(none());
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "ERROR", code: 9n, msg: "held", data: status({ kind: "Busy", value: 4 }) }, 2);
    const error = await failure(uploaded);
    expect(error).toBeInstanceOf(_2faUploadError);
    const failed = error as _2faUploadError;
    expect([failed.name, failed.code, failed.message, failed.detail, failed.nx]).toEqual([
      "_2faUploadError",
      StatusCode.FAILED_PRECONDITION,
      "held",
      { kind: "Busy", value: 4 },
      false,
    ]);
  });

  it("rethrows an ERROR to a bidi stream's reader as the method's class", async () => {
    const { connection, ws } = await establishedStreaming();
    async function* none(): AsyncIterable<ShapesInput> {}
    const items = new _2faClient(connection).relay(none())[Symbol.asyncIterator]();
    const first = items.next();
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "ERROR", code: 9n, msg: "held", data: status({ kind: "Idle" }) }, 2);
    const error = await failure(first);
    expect(error).toBeInstanceOf(_2faRelayError);
    expect((error as _2faRelayError).detail).toEqual({ kind: "Idle" });
  });
});

const CALL: CallContext = { signal: new AbortController().signal, meta: undefined, deadline: undefined };
const NOTIFY: NotifyContext = { meta: undefined };

function corpusApp() {
  const seen: unknown[] = [];
  const impl: _2faHandlers = {
    new(status, context) {
      seen.push(["new", context]);
      return status.kind === "Unknown" ? { kind: "Idle" } : status;
    },
    get(holder, context) {
      seen.push(["get", holder.class, context]);
    },
    delete(context) {
      seen.push(["delete", context]);
    },
    static(context) {
      seen.push(["static", context]);
    },
    echo(value) {
      seen.push(["echo", value]);
      return value.kind === "text" ? { kind: "text", value: value.value.toUpperCase() } : value;
    },
    done(context) {
      seen.push(["done", context]);
    },
    async *feed(items, context) {
      seen.push(["feed", context]);
      for await (const item of items) yield item.kind === "Unknown" ? { kind: "Idle" } : item;
    },
    tail(holder, context) {
      seen.push(["tail", holder.class, context]);
      return [{ kind: "Idle" }, { kind: "Busy", value: 2 }];
    },
    async collect(items, context) {
      seen.push(["collect", context]);
      for await (const item of items) seen.push(["collected", item]);
    },
  };
  return { seen, handlers: register_2faHandlers(impl) };
}

function registered(handlers: Handlers, path: string) {
  const method = handlers.methods().get(path);
  if (method === undefined) throw new Error(`${path} is not registered`);
  return method;
}

describe("the generated registration of the corpus", () => {
  it("registers every client method of _2fa by its path and kind", () => {
    const { handlers } = corpusApp();
    const kinds = [...handlers.methods()].map(([path, { kind }]) => [path, kind]);
    expect(kinds).toEqual([
      ["_2fa/new", "call"],
      ["_2fa/get", "notify"],
      ["_2fa/delete", "notify"],
      ["_2fa/static", "call"],
      ["_2fa/echo", "call"],
      ["_2fa/done", "call"],
      ["_2fa/feed", "bidiStream"],
      ["_2fa/tail", "serverStream"],
      ["_2fa/collect", "clientStream"],
    ]);
  });

  it("runs each streaming handler through the registry with its arguments, items and context", async () => {
    const { seen, handlers } = corpusApp();
    const holder = { status: { kind: "Idle" }, new: 1, class: "a", default: true } satisfies Holder;
    const tail = registered(handlers, "_2fa/tail");
    expect(tail.kind === "serverStream" && [...(tail.run([holder], CALL) as Iterable<unknown>)]).toEqual([
      { kind: "Idle" },
      { kind: "Busy", value: 2 },
    ]);
    async function* sent(): AsyncGenerator<unknown> {
      yield { kind: "Busy", value: 1 };
      yield { kind: "Unknown", name: "Away" };
    }
    const collect = registered(handlers, "_2fa/collect");
    if (collect.kind === "clientStream") await collect.run([], sent(), CALL);
    const feed = registered(handlers, "_2fa/feed");
    const echoed: unknown[] = [];
    if (feed.kind === "bidiStream") for await (const item of feed.run([], sent(), CALL)) echoed.push(item);
    expect(echoed).toEqual([{ kind: "Busy", value: 1 }, { kind: "Idle" }]);
    expect(seen).toEqual([
      ["tail", "a", CALL],
      ["collect", CALL],
      ["collected", { kind: "Busy", value: 1 }],
      ["collected", { kind: "Unknown", name: "Away" }],
      ["feed", CALL],
    ]);
  });

  it("hands the handler named new its argument and its context, and returns its answer", () => {
    const { seen, handlers } = corpusApp();
    const method = registered(handlers, "_2fa/new");
    expect(method.kind === "call" && method.run([{ kind: "Unknown", name: "Away" }], CALL)).toEqual({ kind: "Idle" });
    expect(seen).toEqual([["new", CALL]]);
  });

  it("calls a handler without params with its context alone", async () => {
    const { seen, handlers } = corpusApp();
    const holder: Holder = { status: { kind: "Idle" }, new: 1, class: "a", default: true };
    for (const [path, args] of [
      ["_2fa/get", [holder]],
      ["_2fa/delete", []],
      ["_2fa/static", []],
    ] as const) {
      const method = registered(handlers, path);
      if (method.kind === "call") await method.run(args, CALL);
      else if (method.kind === "notify") await method.run(args, NOTIFY);
    }
    expect(seen).toEqual([
      ["get", "a", NOTIFY],
      ["delete", NOTIFY],
      ["static", CALL],
    ]);
  });

  it("answers a server CALL to a method that returns unit with RESULT null", async () => {
    const { seen, handlers } = corpusApp();
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("_2fa/static", [], []));
    await flush();
    const [answer] = sent;
    expect([sent.length, answer?.stream, answer?.frame.type]).toEqual([1, 1, "RESULT"]);
    const frame = answer?.frame as Extract<Frame, { type: "RESULT" }>;
    expect(decodeData("unit", {}, frame.data, "cbor")).toBeNull();
    expect(seen).toEqual([["static", expect.objectContaining({ deadline: undefined })]]);
  });

  it("answers a server CALL to a method that returns an alias of an alias of unit with RESULT null", async () => {
    expectTypeOf<ReturnType<_2faHandlers["done"]>>().toEqualTypeOf<void | Promise<void>>();
    const { seen, handlers } = corpusApp();
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("_2fa/done", [], []));
    await flush();
    const [answer] = sent;
    expect([sent.length, answer?.stream, answer?.frame.type]).toEqual([1, 1, "RESULT"]);
    const frame = answer?.frame as Extract<Frame, { type: "RESULT" }>;
    expect(decodeData("unit", {}, frame.data, "cbor")).toBeNull();
    expect(seen).toEqual([["done", expect.objectContaining({ deadline: undefined })]]);
  });

  it("answers a server CALL to a method that takes and returns any with the handler's CborItem", async () => {
    const { seen, handlers } = corpusApp();
    const { inbound, sent } = harness(handlers);
    inbound.receive(1, call("_2fa/echo", ["any"], [{ kind: "text", value: "hi" }]));
    await flush();
    const [answer] = sent;
    expect([sent.length, answer?.stream, answer?.frame.type]).toEqual([1, 1, "RESULT"]);
    const frame = answer?.frame as Extract<Frame, { type: "RESULT" }>;
    expect(decodeData("any", {}, frame.data, "cbor")).toEqual({ kind: "text", value: "HI" });
    expect(seen).toEqual([["echo", { kind: "text", value: "hi" }]]);
  });

  it("types any as a CborItem both ways, so a plain value does not compile", () => {
    expectTypeOf<Parameters<_2faHandlers["echo"]>[0]>().toEqualTypeOf<CborItem>();
    expectTypeOf<ReturnType<_2faHandlers["echo"]>>().toEqualTypeOf<CborItem | Promise<CborItem>>();
    expectTypeOf<Shapes["anything"]>().toEqualTypeOf<CborItem>();
    expectTypeOf<ShapesInput["anything"]>().toEqualTypeOf<CborItem>();
    const plain: Pick<_2faHandlers, "echo"> = {
      // @ts-expect-error a number is not a CborItem
      echo: () => 5,
    };
    expect(typeof plain.echo).toBe("function");
  });

  it("adds a second service's methods to the registry it is given", () => {
    const { handlers } = corpusApp();
    const both = registerPromptsHandlers({ show: () => {} }, handlers);
    expect(both).toBe(handlers);
    expect([...both.methods().keys()]).toEqual([
      "_2fa/new",
      "_2fa/get",
      "_2fa/delete",
      "_2fa/static",
      "_2fa/echo",
      "_2fa/done",
      "_2fa/feed",
      "_2fa/tail",
      "_2fa/collect",
      "prompts/show",
    ]);
  });

  it("refuses to register a service twice in one registry", () => {
    const show = { show: () => {} };
    const handlers = registerPromptsHandlers(show);
    expect(() => registerPromptsHandlers(show, handlers)).toThrow(new Error("prompts/show already has a handler"));
    expect(handlers.size).toBe(1);
  });

  it("registers a service with client methods only", async () => {
    const shown: NotifyContext[] = [];
    const handlers = registerPromptsHandlers({ show: (context) => void shown.push(context) });
    const method = registered(handlers, "prompts/show");
    expect([handlers.size, method.kind]).toEqual([1, "notify"]);
    if (method.kind === "notify") await method.run([], NOTIFY);
    expect(shown).toEqual([NOTIFY]);
  });
});
