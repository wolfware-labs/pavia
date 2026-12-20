import { decode, encode, same } from "@pavia/vectors/cbor";
import { type Diag, hexToBytes, parse, patternCount, refs } from "@pavia/vectors/diag";
import { sendProblems } from "@pavia/vectors/scripts";
import { vi } from "vitest";
import {
  type CallOptions,
  CloseCode,
  type Codec,
  type Connection,
  type ConnectOptions,
  connect,
  type WebSocketLike,
} from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  type ContractType,
  Handlers,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import {
  DEFAULT_MAX_FRAME,
  decodeMessage,
  encodeMessages,
  FrameType,
  Key,
  type RawFrame,
  SUBPROTOCOL,
  type WsFrame,
} from "../src/wire/index.js";
import { arrayBufferOf, files, type Json, value } from "./support.js";

const { HELLO, PING, PONG, CLOSE, CALL, ITEM, CANCEL, CREDIT, END, ERROR } = FrameType;
const HEARTBEATS = new Set<number>([PING, PONG]);
const SEND_WITHIN = 5000;
const CONCRETE_SENDS = new Map<number, string>([
  [CALL, "a CALL send"],
  [ITEM, "an ITEM send"],
]);
const ABNORMAL_CLOSURE = 1006;
const ENDED = "the transport is already closed";

/** One case of a client script, `vectors/scripts/*.json` with `"runner": "client"`. */
export interface ClientCase {
  readonly id: string;
  readonly c: Json;
}

/** Every client script case, sorted by file. */
export function clientCases(): ClientCase[] {
  return files("scripts")
    .filter(({ doc }) => doc["runner"] === "client")
    .flatMap(({ file, doc }) =>
      (doc["cases"] as Json[]).map((c) => ({ id: `scripts/${file}#${String(c["id"])}`, c })),
    );
}

/**
 * How a call a script made settled: its value and trailers, or its error. A server stream's value is
 * the list of the items its loop took.
 */
export type CallOutcome =
  | { readonly ok: true; readonly value: unknown; readonly trailers: unknown }
  | { readonly ok: false; readonly error: unknown };

/** Something a script's handler did, at a time on the runner's clock. */
export interface HandlerEvent {
  readonly method: string;
  readonly event: "start" | "settle" | "abort";
  readonly at: number;
}

/** What a script run leaves for checks the wire cannot express. */
export interface Run {
  readonly connection: Connection | undefined;
  readonly warnings: readonly string[];
  /** Each call a `send` of CALL made, by its stream, settled or still pending. */
  readonly calls: ReadonlyMap<number, Promise<CallOutcome>>;
  /** What the case's handlers did, in order. */
  readonly handled: readonly HandlerEvent[];
  /** The iterable each client or bidi stream call was given, by its stream. */
  readonly feeds: ReadonlyMap<number, { readonly returned: boolean }>;
}

interface Started {
  readonly outcome: Promise<CallOutcome>;
  readonly abort: AbortController;
  readonly deadline: boolean;
  /** A server stream's loop, between the items it takes. */
  readonly gate?: Gate | undefined;
  /** The iterable a client or bidi stream call sends its items from. */
  readonly feed?: Feed | undefined;
}

/**
 * The iterable a client or bidi stream call is given: the data of each ITEM send the script holds for
 * the stream, in order, then the end of the iteration when the script sends END, else it stays open. It
 * records whether the client called `return()`, which a client does when it stops pulling early.
 */
class Feed implements AsyncIterableIterator<unknown> {
  returned = false;
  private taken = 0;

  constructor(
    private readonly items: readonly unknown[],
    private readonly ends: boolean,
  ) {}

  [Symbol.asyncIterator](): this {
    return this;
  }

  next(): Promise<IteratorResult<unknown>> {
    const item = this.items[this.taken];
    if (this.taken < this.items.length) {
      this.taken += 1;
      return Promise.resolve({ done: false, value: item });
    }
    if (this.ends) return Promise.resolve({ done: true, value: undefined });
    return new Promise(() => {});
  }

  return(): Promise<IteratorResult<unknown>> {
    this.returned = true;
    return Promise.resolve({ done: true, value: undefined });
  }
}

/** What a CALL send of shape 2 or 3 passes as its iterable, read from the script's later steps. */
interface Items {
  readonly values: readonly unknown[];
  readonly ends: boolean;
}

/**
 * Where a server stream's loop waits after each item it took: released to take the next one, or to
 * leave with `break`. Once the call's END or ERROR reached the client, or the session ended however
 * it ended, the gate stays open, so the loop takes the items left and reaches the terminal frame or
 * the session's end with no CREDIT send to release it.
 */
class Gate {
  private waiting: ((next: boolean) => void) | undefined;
  private opened = false;

  wait(): Promise<boolean> {
    if (this.opened) return Promise.resolve(true);
    return new Promise((resolve) => {
      this.waiting = resolve;
    });
  }

  /** Releases the waiting loop and every later wait, as the call or the session ended. */
  open(): void {
    this.opened = true;
    this.release(true);
  }

  /** Lets the waiting loop take its next item, or `break` when `next` is false; false when no loop waits. */
  release(next: boolean): boolean {
    const waiting = this.waiting;
    this.waiting = undefined;
    waiting?.(next);
    return waiting !== undefined;
  }
}

interface Script {
  readonly server: ScriptServer;
  readonly connection: () => Connection | undefined;
  readonly calls: Map<number, Started>;
  readonly items: ReadonlyMap<FrameSpec, Items>;
  readonly requestEnds: RequestEnds;
}

/** Opens once, for good: the caller's END has reached the handler's call. */
class Latch {
  readonly opened: Promise<void>;
  private open: () => void = () => {};

  constructor() {
    this.opened = new Promise((resolve) => {
      this.open = resolve;
    });
  }

  release(): void {
    this.open();
  }
}

/**
 * The caller's END of each server call to a client-stream method the script registers: one
 * {@link Latch} per server stream whose CALL the client accepted. The client starts handlers in the
 * order it accepted their CALLs, so each handler claims the oldest unclaimed latch of its method.
 */
class RequestEnds {
  private readonly methods = new Set<string>();
  private readonly byStream = new Map<number, Latch>();
  private readonly unclaimed = new Map<string, Latch[]>();

  /** Tracks the calls to `method`. */
  watch(method: string): void {
    this.methods.add(method);
    this.unclaimed.set(method, []);
  }

  /** The client accepted a CALL of `method` on server stream `stream`. */
  accepted(stream: number, method: string): void {
    if (!this.methods.has(method)) return;
    const latch = new Latch();
    this.byStream.set(stream, latch);
    this.unclaimed.get(method)?.push(latch);
  }

  /** The caller's END arrived on server stream `stream`. */
  ended(stream: number): void {
    this.byStream.get(stream)?.release();
  }

  /** The latch of the call whose handler of `method` starts now. */
  claim(method: string): Latch {
    const latch = this.unclaimed.get(method)?.shift();
    if (latch === undefined) throw new Error(`no accepted CALL of ${method} waits for its handler`);
    return latch;
  }
}

/** Hooks a test passes to {@link runClientScript}. */
export interface RunHooks {
  /** Called as soon as `connect()` resolves, before events held from WELCOME are dispatched. */
  readonly onConnection?: (connection: Connection) => void;
}

type Data = { kind: "empty" } | { kind: "cbor"; diag: Diag } | { kind: "exact"; bytes: Uint8Array };

interface FrameSpec {
  readonly stream: number;
  readonly type: number;
  readonly flags: number;
  readonly header: Diag | undefined;
  readonly data: Data;
  readonly codec: Codec;
}

type Step =
  | { verb: "send"; frame: FrameSpec; repeat: number }
  | { verb: "expect"; frame: FrameSpec }
  | { verb: "expect_nothing_within"; ms: number }
  | { verb: "wait"; ms: number }
  | { verb: "close_transport" }
  | { verb: "expect_close"; code: number; within: number };

/**
 * Plays the server's side of a client script against {@link connect} over an in-memory
 * WebSocket (`vectors/README.md`, "Client scripts"). Time is vitest's fake clock, which the
 * caller turns on. Throws naming the first step that fails.
 */
export async function runClientScript(c: Json, hooks: RunHooks = {}): Promise<Run> {
  const id = String(c["id"]);
  const codec = String(c["codec"]);
  const steps = (c["steps"] as Json[]).map((step, index) => parseStep(step, codec, `${id}: step ${index + 1}`));
  const hello = steps[0];
  if (hello?.verb !== "send" || hello.frame.type !== HELLO) {
    throw new Error(`${id}: the first step is not a send of HELLO`);
  }
  refuseStraySends(c["steps"] as Json[], id);
  const handled: HandlerEvent[] = [];
  const requestEnds = new RequestEnds();
  const handlers = handlersOf(c["handlers"] as Json | undefined, handled, id, requestEnds);
  const server = new ScriptServer();
  const warnings: string[] = [];
  let connection: Connection | undefined;
  let failure: Error | undefined;
  const calls = new Map<number, Started>();
  const options: ConnectOptions = {
    ...helloOptions(hello.frame.header),
    ...(handlers === undefined ? {} : { handlers }),
    ...queueOptions(c),
    WebSocket: server.constructorFor(),
    now: () => Date.now(),
    warn: (message) => warnings.push(message),
  };
  connect("ws://127.0.0.1/rt", options).then(
    (established) => {
      connection = established;
      established.addEventListener("close", () => {
        for (const started of calls.values()) started.gate?.open();
      });
      hooks.onConnection?.(established);
    },
    (error: unknown) => {
      failure = error instanceof Error ? error : new Error(String(error));
    },
  );
  server.socket().open(SUBPROTOCOL);
  await settle();
  let explained = false;
  const script: Script = {
    server,
    connection: () => connection,
    calls,
    items: itemsOf(steps, id),
    requestEnds,
  };
  for (const [index, step] of steps.entries()) {
    const where = `${id}: step ${index + 1} (${step.verb})`;
    const problem = await play(step, script);
    if (problem !== undefined) throw new Error(`${where}: ${problem}`);
    if (step.verb === "expect_close" || step.verb === "close_transport") explained = true;
  }
  if (failure !== undefined && !explained) {
    throw new Error(`${id}: connect() failed and no step expects it: ${failure.message}`);
  }
  const outcomes = new Map([...calls].map(([stream, started]) => [stream, started.outcome]));
  const feeds = new Map(
    [...calls].flatMap(([stream, { feed }]) => (feed === undefined ? [] : [[stream, feed] as const])),
  );
  return { connection, warnings, calls: outcomes, handled, feeds };
}

/**
 * For each CALL send of shape 2 or 3, the data of the ITEM sends on its stream after it, once for each
 * repeat of the send, and whether an END
 * send on that stream follows, up to the next `close_transport`.
 */
function itemsOf(steps: readonly Step[], id: string): Map<FrameSpec, Items> {
  const found = new Map<FrameSpec, Items>();
  steps.forEach((step, index) => {
    if (step.verb !== "send" || step.frame.type !== CALL) return;
    const shape = entry(step.frame.header, Key.SHAPE);
    if (shape?.kind !== "uint" || (shape.value !== 2n && shape.value !== 3n)) return;
    const values: unknown[] = [];
    let ends = false;
    for (const [at, later] of steps.entries()) {
      if (at <= index) continue;
      if (later.verb === "close_transport") break;
      if (later.verb !== "send" || later.frame.stream !== step.frame.stream) continue;
      if (later.frame.type === END) {
        ends = true;
        break;
      }
      if (later.frame.type !== ITEM) continue;
      const data = argumentsOf(later.frame.data, later.frame.codec);
      if (data === undefined) throw new Error(`${id}: step ${at + 1}: an ITEM send needs concrete data`);
      for (let n = 0; n < later.repeat; n++) values.push(value(data));
    }
    found.set(step.frame, { values, ends });
  });
  return found;
}

/** Throws at the first `send` of the script that {@link sendProblems} refuses. */
function refuseStraySends(steps: readonly Json[], id: string): void {
  const [first] = sendProblems(steps);
  if (first !== undefined) throw new Error(`${id}: step ${first.step + 1}: ${first.problem}`);
}

type ScriptOptions = "discloseInternalErrors" | "maxPendingNotifications" | "maxPendingNotifyBytes";

function queueOptions(c: Json): Pick<ConnectOptions, ScriptOptions> {
  const queue = (c["notify_queue"] as Json | undefined) ?? {};
  const count = queue["max_notifications"] as number | undefined;
  const bytes = queue["max_bytes"] as number | undefined;
  return {
    ...(c["disclose_internal_errors"] === true ? { discloseInternalErrors: true } : {}),
    ...(count === undefined ? {} : { maxPendingNotifications: count }),
    ...(bytes === undefined ? {} : { maxPendingNotifyBytes: bytes }),
  };
}

/**
 * The case's `handlers` as a registry, each method taking its `params` and answering with values of
 * type `any`, and recording when it starts, settles (unary and notify kinds) and sees its signal abort.
 */
function handlersOf(
  table: Json | undefined,
  handled: HandlerEvent[],
  id: string,
  requestEnds: RequestEnds,
): Handlers | undefined {
  if (table === undefined) return undefined;
  const handlers = new Handlers();
  for (const [method, body] of Object.entries(table) as [string, Json][]) {
    const params = body["params"] as ContractType[];
    const record = (event: HandlerEvent["event"]) => handled.push({ method, event, at: Date.now() });
    const settled = <T>(promise: Promise<T>) => promise.finally(() => record("settle"));
    if (body["kind"] === "server_stream" || body["kind"] === "client_stream" || body["kind"] === "bidi_stream") {
      streamHandler(handlers, method, params, body, { record, requestEnds, id });
      continue;
    }
    if (body["kind"] === "notify") {
      const ms = body["settles_after_ms"] as number | undefined;
      handlers.notify({ method, params, types: {} }, () => {
        record("start");
        if (body["hangs"] === true) return new Promise<void>(() => {});
        return settled(new Promise<void>((resolve) => setTimeout(resolve, ms ?? 0)));
      });
      continue;
    }
    const text = body["returns"];
    const returns = typeof text === "string" ? scriptDiag(text, `${id}: ${method} returns`) : undefined;
    handlers.call({ method, params, returns: "any", error: "any", types: {} }, (_, { signal }) => {
      record("start");
      signal.addEventListener("abort", () => record("abort"), { once: true });
      if (typeof body["throws"] === "string") {
        record("settle");
        throw new Error(body["throws"]);
      }
      if (returns !== undefined) return settled(Promise.resolve(value(returns)));
      return settled(new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason))));
    });
  }
  return handlers;
}

interface StreamHooks {
  readonly record: (event: HandlerEvent["event"]) => void;
  readonly requestEnds: RequestEnds;
  readonly id: string;
}

function listed(body: Json, field: string, where: string): unknown[] {
  return ((body[field] as string[] | undefined) ?? []).map((text) => value(scriptDiag(text, `${where} ${field}`)));
}

/**
 * Registers the script handler `body` of a streaming kind: what it yields, returns or stops reading
 * is the script's.
 */
function streamHandler(
  handlers: Handlers,
  method: string,
  params: ContractType[],
  body: Json,
  { record, requestEnds, id }: StreamHooks,
): void {
  const where = `${id}: ${method}`;
  const watching = (signal: AbortSignal) => {
    record("start");
    signal.addEventListener("abort", () => record("abort"), { once: true });
  };
  if (body["kind"] === "server_stream") {
    const yields = listed(body, "yields", where);
    handlers.serverStream({ method, params, yields: "any", error: "any", types: {} }, (_, { signal }) => {
      watching(signal);
      return (async function* () {
        yield* yields;
        if (typeof body["throws"] === "string") throw new Error(body["throws"]);
        if (body["hangs"] === true) {
          await new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
        }
      })();
    });
    return;
  }
  if (body["kind"] === "bidi_stream") {
    const yields = listed(body, "yields", where);
    const signature = { method, params, accepts: "any", yields: "any", error: "any", types: {} } as const;
    handlers.bidiStream(signature, (_, items, { signal }) => {
      watching(signal);
      if (body["echo"] !== true) return yields;
      return (async function* () {
        for await (const item of items) yield item;
      })();
    });
    return;
  }
  const [result] = listed({ returns: [body["returns"]] }, "returns", where);
  const returnsAfter = body["returns_after"] as number | undefined;
  const stopsAfter = body["stops_after"] as number | undefined;
  requestEnds.watch(method);
  const signature = { method, params, accepts: "any", returns: "any", error: "any", types: {} } as const;
  handlers.clientStream(signature, async (_, items, { signal }) => {
    watching(signal);
    const latch = requestEnds.claim(method);
    let taken = 0;
    if (returnsAfter === 0) return result;
    for await (const item of items) {
      void item;
      taken++;
      if (returnsAfter !== undefined && taken >= returnsAfter) return result;
      if (stopsAfter !== undefined && taken >= stopsAfter) break;
    }
    if (stopsAfter !== undefined) await latch.opened;
    return result;
  });
}

function scriptDiag(text: string, where: string): Diag {
  const d = parse(text);
  if (patternCount(d) !== 0) throw new Error(`${where} is concrete: no *, ... or $name`);
  return d;
}

type Problem = string | undefined;

async function play(step: Step, script: Script): Promise<Problem> {
  const socket = script.server.socket();
  switch (step.verb) {
    case "send": {
      socket.passing = step.frame.type;
      try {
        const problem = ask(step.frame, script);
        if (problem !== undefined) return problem;
        for (let n = 0; n < step.repeat; n++) {
          const { stream, type } = step.frame;
          const window = type === PONG ? 0 : SEND_WITHIN;
          if (!(await within(window, () => socket.has(stream, type)))) {
            return `the client sent nothing on stream ${stream} within ${window} ms`;
          }
          const problem = mismatch(step.frame, socket.take(stream, type) as WsFrame);
          if (problem !== undefined) return problem;
        }
      } finally {
        socket.passing = undefined;
      }
      return undefined;
    }
    case "expect":
      if (!socket.deliver(step.frame)) return ENDED;
      if (step.frame.type === END || step.frame.type === ERROR) script.calls.get(step.frame.stream)?.gate?.open();
      serveStep(step.frame, script);
      await settle();
      return undefined;
    case "wait":
      await vi.advanceTimersByTimeAsync(step.ms);
      return undefined;
    case "expect_nothing_within": {
      if (socket.dropped) return ENDED;
      await vi.advanceTimersByTimeAsync(step.ms);
      if (socket.unread !== 0) return `the client sent ${socket.unread} frames`;
      return socket.closedWith === undefined ? undefined : `the client closed its transport with ${socket.closedWith}`;
    }
    case "close_transport":
      if (!socket.drop(ABNORMAL_CLOSURE)) return ENDED;
      await settle();
      return undefined;
    case "expect_close": {
      const wanted = 4000 + step.code;
      if (!(await within(step.within, () => socket.closedWith !== undefined))) {
        return `the client did not close its transport within ${step.within} ms`;
      }
      return socket.closedWith === wanted ? undefined : `closed with ${socket.closedWith}, not ${wanted}`;
    }
  }
}

function serveStep(frame: FrameSpec, script: Script): void {
  if (frame.stream % 2 === 0) return;
  if (frame.type === CALL) {
    const method = entry(frame.header, Key.METHOD);
    const refused = script.server.socket().has(frame.stream, ERROR);
    if (method?.kind === "text" && !refused) script.requestEnds.accepted(frame.stream, method.value);
  } else if (frame.type === END) {
    script.requestEnds.ended(frame.stream);
  }
}

function ask(frame: FrameSpec, script: Script): Problem {
  switch (frame.type) {
    case CLOSE:
      return askToClose(frame, script.connection());
    case CALL:
      return askToCall(frame, script);
    case CREDIT: {
      const gate = script.calls.get(frame.stream)?.gate;
      if (gate !== undefined && !script.server.socket().has(frame.stream, CREDIT)) gate.release(true);
      return undefined;
    }
    case CANCEL: {
      const started = script.calls.get(frame.stream);
      if (started === undefined) return `a CANCEL send needs a call on stream ${frame.stream}`;
      if (started.gate?.release(false)) return undefined;
      if (!started.deadline) started.abort.abort();
      return undefined;
    }
    default:
      return undefined;
  }
}

/** What a CALL send asks the client to call, read from its frame. */
interface CallRequest {
  readonly method: string;
  readonly shape: bigint;
  readonly args: readonly unknown[];
  readonly params: ContractType[];
  readonly deadline: number | undefined;
  readonly meta: Map<string, string | Uint8Array> | undefined;
}

function callRequest(frame: FrameSpec): CallRequest | string {
  const method = entry(frame.header, Key.METHOD);
  const shape = entry(frame.header, Key.SHAPE);
  const deadline = entry(frame.header, Key.DEADLINE);
  const meta = entry(frame.header, Key.META);
  const args = argumentsOf(frame.data, frame.codec);
  if (method?.kind !== "text") return "a CALL send needs a concrete method (key 2)";
  if (shape !== undefined && shape.kind !== "uint") return "a CALL send's shape (key 5) is not a uint";
  if (deadline !== undefined && deadline.kind !== "uint") return "a CALL send's deadline (key 4) is not a uint";
  if (args?.kind !== "array") return "a CALL send's data is not an argument array";
  const metaInput = scriptMeta(meta);
  if (typeof metaInput === "string") return metaInput;
  return {
    method: method.value,
    shape: shape?.value ?? 0n,
    args: args.items.map(value),
    params: args.items.map(() => "any"),
    deadline: deadline === undefined ? undefined : Number(deadline.value),
    meta: metaInput,
  };
}

function askToCall(frame: FrameSpec, script: Script): Problem {
  const connection = script.connection();
  if (connection === undefined) return "a CALL send needs an established session";
  const request = callRequest(frame);
  if (typeof request === "string") return request;
  if (request.shape === 1n) return askToStream(frame.stream, request, connection, script);
  const items = script.items.get(frame);
  if (items !== undefined) {
    const feed = new Feed(items.values, items.ends);
    return request.shape === 3n
      ? askToStream(frame.stream, request, connection, script, feed)
      : askToUpload(frame.stream, request, connection, script, feed);
  }
  if (request.shape !== 0n) return `shape ${request.shape}: the runner drives CALL sends of shapes 0 to 3`;
  const signature: CallSignature = {
    method: request.method,
    params: request.params,
    returns: "any",
    error: "any",
    types: {},
  };
  const abort = new AbortController();
  let trailers: unknown;
  const outcome = connection
    .call(signature, request.args, { ...callOptions(request, abort), onTrailers: (received) => (trailers = received) })
    .then(
      (result): CallOutcome => ({ ok: true, value: result, trailers }),
      (error: unknown): CallOutcome => ({ ok: false, error }),
    );
  script.calls.set(frame.stream, { outcome, abort, deadline: request.deadline !== undefined });
  return undefined;
}

/**
 * Calls a server-stream method in a `for await` loop, which takes the first item at once and waits
 * at a {@link Gate} after each one: a later CREDIT send lets it take the next, a CANCEL send makes it
 * leave with `break`. With a `feed` it calls a bidirectional-stream method the same way, sending the
 * feed's items.
 */
function askToStream(
  stream: number,
  request: CallRequest,
  connection: Connection,
  script: Script,
  feed?: Feed,
): Problem {
  const abort = new AbortController();
  const gate = new Gate();
  let trailers: unknown;
  const items: unknown[] = [];
  const options = { ...callOptions(request, abort), onTrailers: (received: unknown) => (trailers = received) };
  const received = (): AsyncIterable<unknown> => {
    if (feed === undefined) {
      const signature: ServerStreamSignature = {
        method: request.method,
        params: request.params,
        yields: "any",
        error: "any",
        types: {},
      };
      return connection.serverStream(signature, request.args, options);
    }
    const signature: BidiStreamSignature = {
      method: request.method,
      params: request.params,
      accepts: "any",
      yields: "any",
      error: "any",
      types: {},
    };
    return connection.bidiStream(signature, request.args, feed, options);
  };
  const outcome = (async () => {
    for await (const item of received()) {
      items.push(item);
      if (!(await gate.wait())) break;
    }
    return items;
  })().then(
    (taken): CallOutcome => ({ ok: true, value: taken, trailers }),
    (error: unknown): CallOutcome => ({ ok: false, error }),
  );
  script.calls.set(stream, { outcome, abort, deadline: request.deadline !== undefined, gate, feed });
  return undefined;
}

/** Calls a client-stream method with the `feed` as its items, which resolves with the RESULT. */
function askToUpload(
  stream: number,
  request: CallRequest,
  connection: Connection,
  script: Script,
  feed: Feed,
): Problem {
  const signature: ClientStreamSignature = {
    method: request.method,
    params: request.params,
    accepts: "any",
    returns: "any",
    error: "any",
    types: {},
  };
  const abort = new AbortController();
  let trailers: unknown;
  const options = { ...callOptions(request, abort), onTrailers: (received: unknown) => (trailers = received) };
  const outcome = connection.clientStream(signature, request.args, feed, options).then(
    (result): CallOutcome => ({ ok: true, value: result, trailers }),
    (error: unknown): CallOutcome => ({ ok: false, error }),
  );
  script.calls.set(stream, { outcome, abort, deadline: request.deadline !== undefined, feed });
  return undefined;
}

function callOptions(request: CallRequest, abort: AbortController): CallOptions {
  return {
    signal: abort.signal,
    ...(request.deadline === undefined ? {} : { deadline: request.deadline }),
    ...(request.meta === undefined ? {} : { meta: request.meta }),
  };
}

function argumentsOf(data: Data, codec: Codec): Diag | undefined {
  if (data.kind === "cbor") return data.diag;
  if (data.kind === "exact" && codec === "json") return parse(new TextDecoder().decode(data.bytes));
  return undefined;
}

function scriptMeta(meta: Diag | undefined): Map<string, string | Uint8Array> | undefined | string {
  if (meta === undefined) return undefined;
  if (meta.kind !== "map") return "a CALL send's meta (key 3) is not a map";
  const out = new Map<string, string | Uint8Array>();
  for (const [name, item] of meta.entries) {
    if (name.kind !== "text" || (item.kind !== "text" && item.kind !== "bytes")) {
      return "a CALL send's meta (key 3) maps text to text or bytes";
    }
    out.set(name.value, item.value);
  }
  return out;
}

function askToClose(frame: FrameSpec, connection: Connection | undefined): string | undefined {
  if (connection === undefined) return "a CLOSE send needs an established session";
  const code = entry(frame.header, Key.CODE);
  const msg = entry(frame.header, Key.MSG);
  if (code?.kind !== "uint") return "a CLOSE send needs a concrete code (key 6)";
  if (msg !== undefined && msg.kind !== "text") return "a CLOSE send's msg (key 7) is not concrete text";
  void connection.close(Number(code.value) as CloseCode, msg?.value);
  return undefined;
}

function helloOptions(header: Diag | undefined): Pick<ConnectOptions, "codecs" | "caps" | "contract" | "limits"> {
  const texts = (d: Diag | undefined) =>
    d?.kind === "array" && d.items.every((item) => item.kind === "text")
      ? d.items.map((item) => (item as { value: string }).value)
      : undefined;
  const codecs = texts(entry(header, Key.CODECS));
  const caps = texts(entry(header, Key.CAPS));
  const contract = entry(header, Key.CONTRACT);
  const maxCalls = entry(entry(header, Key.LIMITS), Key.MAX_CALLS);
  const maxFrame = entry(entry(header, Key.LIMITS), Key.MAX_FRAME);
  const window = entry(entry(header, Key.LIMITS), Key.WINDOW);
  const limits = {
    ...(maxCalls?.kind === "uint" ? { maxCalls: maxCalls.value } : {}),
    ...(maxFrame?.kind === "uint" ? { maxFrame: maxFrame.value } : {}),
    ...(window?.kind === "uint" ? { window: window.value } : {}),
  };
  return {
    ...(Object.keys(limits).length === 0 ? {} : { limits }),
    ...(codecs === undefined ? {} : { codecs: codecs as Codec[] }),
    ...(caps === undefined ? {} : { caps }),
    ...(contract?.kind === "bytes" ? { contract: contract.value } : {}),
  };
}

function entry(map: Diag | undefined, key: number): Diag | undefined {
  if (map?.kind !== "map") return undefined;
  return map.entries.find(([k]) => k.kind === "uint" && k.value === BigInt(key))?.[1];
}

function mismatch(spec: FrameSpec, got: WsFrame): string | undefined {
  const { frame } = got;
  if (frame.type !== spec.type) return `got frame type ${frame.type}, not ${spec.type}`;
  if (frame.flags !== spec.flags) return `got flags ${frame.flags}, not ${spec.flags}`;
  if (spec.header === undefined) {
    if (frame.header.length !== 0) return "got a header, expected none";
  } else if (frame.header.length === 0 || !matches(spec.header, decode(frame.header))) {
    return `header does not match: got ${frame.header.length} bytes`;
  }
  switch (spec.data.kind) {
    case "empty":
      return frame.data.length === 0 ? undefined : `got ${frame.data.length} data bytes, expected none`;
    case "exact":
      return sameBytes(frame.data, spec.data.bytes) ? undefined : "data bytes differ";
    case "cbor":
      return frame.data.length !== 0 && matches(spec.data.diag, decode(frame.data)) ? undefined : "data does not match";
  }
}

/** Whether `value` matches `pattern`: `*`, open maps, map entries in any order. */
function matches(pattern: Diag, value: Diag): boolean {
  switch (pattern.kind) {
    case "any":
      return true;
    case "ref":
      return false;
    case "array":
      return (
        value.kind === "array" &&
        pattern.items.length === value.items.length &&
        pattern.items.every((item, i) => matches(item, value.items[i] as Diag))
      );
    case "map":
      return (
        value.kind === "map" &&
        (pattern.open || pattern.entries.length === value.entries.length) &&
        assign(pattern.entries, value.entries, new Array<boolean>(value.entries.length).fill(false))
      );
    case "tag":
      return value.kind === "tag" && value.tag === pattern.tag && matches(pattern.value, value.value);
    default:
      return same(pattern, value);
  }
}

function assign(entries: readonly [Diag, Diag][], values: readonly [Diag, Diag][], used: boolean[]): boolean {
  const [first, ...rest] = entries;
  if (first === undefined) return true;
  for (const [index, [key, value]] of values.entries()) {
    if (used[index] || !matches(first[0], key) || !matches(first[1], value)) continue;
    used[index] = true;
    if (assign(rest, values, used)) return true;
    used[index] = false;
  }
  return false;
}

function dataBytes(data: Data): Uint8Array {
  switch (data.kind) {
    case "empty":
      return new Uint8Array();
    case "exact":
      return data.bytes;
    case "cbor":
      return encode(data.diag);
  }
}

function sameBytes(a: Uint8Array, b: Uint8Array): boolean {
  return a.length === b.length && a.every((byte, i) => byte === b[i]);
}

async function settle(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

async function within(ms: number, done: () => boolean): Promise<boolean> {
  const deadline = Date.now() + ms;
  await settle();
  while (!done()) {
    if (vi.getTimerCount() === 0 || Date.now() >= deadline) return false;
    await vi.advanceTimersToNextTimerAsync();
    if (Date.now() > deadline) return false;
  }
  return true;
}

function parseStep(step: Json, codec: string, where: string): Step {
  const entries = Object.entries(step);
  if (entries.length !== 1) throw new Error(`${where}: a step has exactly one verb`);
  const [verb, body] = entries[0] as [string, Json];
  switch (verb) {
    case "send":
      return { verb, frame: parseFrame(body, codec, where, true), repeat: (body["repeat"] as number | undefined) ?? 1 };
    case "expect":
      return { verb, frame: parseFrame(body, codec, where, false) };
    case "expect_nothing_within":
    case "wait":
      return { verb, ms: body["ms"] as number };
    case "close_transport":
      return { verb };
    case "expect_close": {
      const name = String(body["code"]);
      if (!Object.hasOwn(CloseCode, name)) throw new Error(`${where}: unknown close code ${name}`);
      return { verb, code: CloseCode[name as keyof typeof CloseCode], within: body["within_ms"] as number };
    }
    default:
      throw new Error(`${where}: unknown verb ${verb}`);
  }
}

function parseFrame(body: Json, caseCodec: string, where: string, patterns: boolean): FrameSpec {
  if (body["capture"] !== undefined) throw new Error(`${where}: a client script captures nothing`);
  const concrete = patterns ? CONCRETE_SENDS.get(body["type"] as number) : "an expect";
  const diag = (text: string): Diag => {
    const d = parse(text);
    if (concrete !== undefined && patternCount(d) !== 0) {
      throw new Error(`${where}: ${concrete} is concrete: no *, ... or $name`);
    }
    if (patterns && refs(d).length !== 0) throw new Error(`${where}: a client script uses no $name`);
    return d;
  };
  const codec = (body["codec"] as string | undefined) ?? caseCodec;
  if (codec !== "cbor" && codec !== "json") throw new Error(`${where}: unknown codec ${codec}`);
  const data = dataOf(body["data"], body["data_hex"], codec, diag);
  const header = body["header"];
  return {
    stream: body["stream"] as number,
    type: body["type"] as number,
    flags: (body["flags"] as number | undefined) ?? 0,
    header: typeof header === "string" ? diag(header) : undefined,
    data,
    codec,
  };
}

function dataOf(text: unknown, dataHex: unknown, codec: Codec, diag: (text: string) => Diag): Data {
  if (typeof text === "string") {
    if (codec === "json") return { kind: "exact", bytes: new TextEncoder().encode(text) };
    return { kind: "cbor", diag: diag(text) };
  }
  if (typeof dataHex === "string") return { kind: "exact", bytes: hexToBytes(dataHex) };
  return { kind: "empty" };
}

/** The server's end of the in-memory WebSocket. */
class ScriptServer {
  private current: ScriptSocket | undefined;

  constructorFor(): new (url: string, protocols: string | string[]) => WebSocketLike {
    const register = (socket: ScriptSocket) => {
      this.current = socket;
    };
    return class extends ScriptSocket {
      constructor() {
        super();
        register(this);
      }
    };
  }

  socket(): ScriptSocket {
    if (this.current === undefined) throw new Error("the client opened no WebSocket");
    return this.current;
  }
}

class ScriptSocket implements WebSocketLike {
  binaryType = "blob";
  protocol = "";
  bufferedAmount = 0;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { readonly data: unknown }) => void) | null = null;
  onclose: ((event: { readonly code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  passing: number | undefined;
  closedWith: number | undefined;
  dropped = false;
  private readonly inbox: WsFrame[] = [];

  open(protocol: string): void {
    this.protocol = protocol;
    this.onopen?.({});
  }

  send(data: Uint8Array): void {
    for (const frame of decodeMessage(data, DEFAULT_MAX_FRAME)) {
      const { type } = frame.frame;
      if (type === PING && this.passing !== PING) {
        queueMicrotask(() => this.reply(frame.stream, { ...frame.frame, type: PONG }));
        continue;
      }
      this.inbox.push(frame);
    }
  }

  close(code?: number): void {
    this.closedWith ??= code;
  }

  get unread(): number {
    return this.inbox.filter((received) => !HEARTBEATS.has(received.frame.type)).length;
  }

  has(stream: number, type: number): boolean {
    return this.index(stream, type) >= 0;
  }

  take(stream: number, type: number): WsFrame | undefined {
    const index = this.index(stream, type);
    return index < 0 ? undefined : this.inbox.splice(index, 1)[0];
  }

  private index(stream: number, type: number): number {
    const wanted = (frame: RawFrame) => frame.type === type || !HEARTBEATS.has(frame.type);
    return this.inbox.findIndex((received) => received.stream === stream && wanted(received.frame));
  }

  deliver(spec: FrameSpec): boolean {
    const header = spec.header === undefined ? new Uint8Array() : encode(spec.header);
    return this.reply(spec.stream, { type: spec.type, flags: spec.flags, header, data: dataBytes(spec.data) });
  }

  drop(code: number): boolean {
    if (this.closedWith !== undefined || this.dropped) return false;
    this.dropped = true;
    this.onclose?.({ code });
    return true;
  }

  private reply(stream: number, frame: RawFrame): boolean {
    if (this.closedWith !== undefined || this.dropped) return false;
    for (const message of encodeMessages([{ stream, frame }], DEFAULT_MAX_FRAME)) {
      this.onmessage?.({ data: arrayBufferOf(message) });
    }
    return true;
  }
}
