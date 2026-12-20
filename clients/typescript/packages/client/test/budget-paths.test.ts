import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type DataError, StatusCode } from "../src/index.js";
import {
  type CallSignature,
  Handlers,
  type NotifySignature,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, encodeData, type Frame } from "../src/wire/index.js";
import { VALUE_COST, decodedFloor } from "../src/budget.js";
import { MAX_FRAME_FLOOR } from "../src/wire.js";
import { data, error, item, iterate } from "./call-frames.js";
import { establishedQuietly, FakeSocket } from "./fake-socket.js";
import { call, flush, harness } from "./inbound-harness.js";
import { failure } from "./support.js";

const LIST = { list: "u8" } as const;
const FLOOR = decodedFloor(MAX_FRAME_FLOOR);
const SMALL = { limits: { maxFrame: BigInt(MAX_FRAME_FLOOR) }, maxDecoded: FLOOR } as const;
const FITS = (FLOOR - VALUE_COST) / VALUE_COST;
const FITTING = Math.floor(FITS);
const PAST = FITTING + 1;

const LOOKUP: CallSignature = { method: "peer/list", params: [], returns: LIST, error: LIST, types: {} };
const STREAM: ServerStreamSignature = { method: "peer/stream", params: [], yields: LIST, error: LIST, types: {} };

function bytes(count: number): number[] {
  return Array.from({ length: count }, () => 1);
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("a data section past the decoded-size limit of a connection", () => {
  it("is sized so that one more element passes the limit", () => {
    expect([FLOOR, VALUE_COST * (FITTING + 1), VALUE_COST * (PAST + 1)]).toEqual([65_567, 65_536, 65_568]);
  });

  it("fails a call locally with INTERNAL for a RESULT past it, and goes on", async () => {
    const { connection, ws } = await establishedQuietly({}, SMALL);
    const taken = connection.call(LOOKUP, []);
    ws.receive({ type: "RESULT", data: data(LIST, bytes(FITTING)) }, 2);
    await expect(taken).resolves.toHaveLength(FITTING);
    const refused = connection.call(LOOKUP, []);
    ws.receive({ type: "RESULT", data: data(LIST, bytes(PAST)) }, 4);
    const internal = await failure(refused);
    expect([internal.code, internal.nx]).toEqual([StatusCode.INTERNAL, false]);
    expect((internal.cause as DataError).reason).toBe("over_budget");
    expect(ws.sent.filter((frame) => frame.type === "CANCEL")).toEqual([]);
    const next = connection.call(LOOKUP, []);
    ws.receive({ type: "RESULT", data: data(LIST, [1]) }, 6);
    await expect(next).resolves.toEqual([1]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("fails a call locally with INTERNAL for an ERROR detail past it", async () => {
    const { connection, ws } = await establishedQuietly({}, SMALL);
    const taken = connection.call(LOOKUP, []);
    ws.receive(error(StatusCode.NOT_FOUND, { data: data(LIST, bytes(FITTING)) }), 2);
    const found = await failure(taken);
    expect([found.code, found.detail]).toEqual([StatusCode.NOT_FOUND, bytes(FITTING)]);
    const refused = connection.call(LOOKUP, []);
    ws.receive(error(StatusCode.NOT_FOUND, { data: data(LIST, bytes(PAST)) }), 4);
    const internal = await failure(refused);
    expect(internal.code).toBe(StatusCode.INTERNAL);
    expect((internal.cause as DataError).reason).toBe("over_budget");
    expect(connection.closedWith).toBeUndefined();
  });

  it("rejects INTERNAL and sends CANCEL for an ITEM past it, after the good items", async () => {
    const { connection, ws } = await establishedQuietly({ caps: ["streams"] }, { caps: ["streams"], ...SMALL });
    const items = iterate(connection.serverStream(STREAM, []));
    const first = items.next();
    ws.receive(item(bytes(FITTING), LIST), 2);
    ws.receive(item(bytes(PAST), LIST), 2);
    await expect(first).resolves.toMatchObject({ done: false });
    const internal = await failure(items.next());
    expect([internal.code, internal.nx]).toEqual([StatusCode.INTERNAL, false]);
    expect((internal.cause as DataError).reason).toBe("over_budget");
    const types = ws.sent.map((frame) => frame.type).filter((type) => type === "CALL" || type === "CANCEL");
    expect(types).toEqual(["CALL", "CANCEL"]);
    expect(connection.closedWith).toBeUndefined();
  });

  it("answers a server CALL whose arguments pass it INVALID_ARGUMENT, nx, without running the handler", async () => {
    const confirm: CallSignature = { method: "chat/confirm", params: [LIST], returns: "bool", types: {} };
    let runs = 0;
    const handlers = new Handlers().call(confirm, () => (runs++, true));
    const { ws } = await establishedQuietly({ caps: ["server-calls"] }, { ...SMALL, handlers });
    const args = (count: number): Frame => ({
      type: "CALL",
      method: "chat/confirm",
      shape: 0n,
      data: encodeData({ tuple: [LIST] }, {}, [bytes(count)], "cbor"),
    });
    ws.receive(args(FITTING - 1), 1);
    ws.receive(args(FITTING), 3);
    await vi.advanceTimersByTimeAsync(0);
    const answer = (stream: number) => ws.sentOn.find((sent) => sent.stream === stream)?.frame;
    expect([answer(1)?.type, answer(3)?.type, runs]).toEqual(["RESULT", "ERROR", 1]);
    expect(answer(3)).toMatchObject({ type: "ERROR", code: BigInt(StatusCode.INVALID_ARGUMENT), nx: true });
  });

  it("drops and logs a NOTIFY whose arguments pass it, running no handler", async () => {
    const notice: NotifySignature = { method: "chat/system_notice", params: [LIST], types: {} };
    const seen: number[] = [];
    const warn = vi.fn();
    const handlers = new Handlers().notify(notice, (args) => void seen.push((args[0] as number[]).length));
    const { ws } = await establishedQuietly({}, { ...SMALL, handlers, warn });
    const frame = (count: number): Frame => ({
      type: "NOTIFY",
      method: "chat/system_notice",
      data: encodeData({ tuple: [LIST] }, {}, [bytes(count)], "cbor"),
    });
    ws.receive(frame(FITTING - 1));
    ws.receive(frame(FITTING));
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toEqual([FITTING - 1]);
    expect(warn).toHaveBeenCalledWith("pavia: NOTIFY chat/system_notice failed: DataError");
  });
});

describe("Inbound with a decoded-size limit", () => {
  const confirm: CallSignature = { method: "chat/confirm", params: [LIST], returns: "bool", types: {} };
  const notice: NotifySignature = { method: "chat/system_notice", params: [LIST], types: {} };
  const limits = { ...DEFAULT_DATA_LIMITS, maxDecoded: VALUE_COST * (3 + 2) };

  it("takes the arguments of a CALL at exactly the limit and refuses one element more", async () => {
    const handlers = new Handlers().call(confirm, () => true);
    const { inbound, sent } = harness(handlers, {}, "cbor", limits);
    inbound.receive(1, call("chat/confirm", [LIST], [[1, 2, 3]]));
    inbound.receive(3, call("chat/confirm", [LIST], [[1, 2, 3, 4]]));
    await flush();
    expect(sent.map(({ stream, frame }) => [stream, frame.type])).toEqual([
      [3, "ERROR"],
      [1, "RESULT"],
    ]);
    expect(sent[0]?.frame).toMatchObject({ code: BigInt(StatusCode.INVALID_ARGUMENT), nx: true });
  });

  it("runs the handler of a NOTIFY at exactly the limit and logs the one past it", async () => {
    const seen: unknown[] = [];
    const handlers = new Handlers().notify(notice, (args) => void seen.push(args[0]));
    const { inbound, warnings } = harness(handlers, {}, "cbor", limits);
    const frame = (values: number[]) => ({
      type: "NOTIFY" as const,
      method: "chat/system_notice",
      data: encodeData({ tuple: [LIST] }, {}, [values], "cbor"),
    });
    inbound.notify(frame([1, 2, 3]));
    inbound.notify(frame([1, 2, 3, 4]));
    await vi.advanceTimersByTimeAsync(0);
    expect([seen, warnings]).toEqual([[[1, 2, 3]], ["pavia: NOTIFY chat/system_notice failed: DataError"]]);
  });
});
