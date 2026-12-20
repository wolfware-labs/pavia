import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type CborItem, StatusCode } from "../src/index.js";
import { type ContractType, type NotifySignature } from "../src/generated/index.js";
import { encodeData } from "../src/wire/index.js";
import { establishedQuietly, FakeSocket } from "./fake-socket.js";
import { hexToBytes, statusError, welcome } from "./support.js";

const TYPING: NotifySignature = { method: "chat/typing", params: ["string", "u8"], types: {} };

/** The u8 1 inside `levels` lists, with its type. */
function nestedLists(levels: number): { type: ContractType; value: unknown } {
  let type: ContractType = "u8";
  let value: unknown = 1;
  for (let i = 0; i < levels; i++) {
    type = { list: type };
    value = [value];
  }
  return { type, value };
}

/** The uint 1 inside a run of `tags` tags 5. */
function tagged(tags: number): CborItem {
  let item: CborItem = { kind: "uint", value: 1n };
  for (let i = 0; i < tags; i++) item = { kind: "tag", tag: 5n, item };
  return item;
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("notify", () => {
  it("sends NOTIFY on stream 0 with the method and the arguments, and returns nothing", async () => {
    const { connection, ws } = await establishedQuietly();
    expect(connection.notify(TYPING, ["lobby", 3])).toBeUndefined();
    const data = encodeData({ tuple: ["string", "u8"] }, {}, ["lobby", 3], "cbor");
    expect(ws.sentOn.filter(({ frame }) => frame.type === "NOTIFY")).toEqual([
      { stream: 0, frame: { type: "NOTIFY", method: "chat/typing", data } },
    ]);
  });

  it("sends notification metadata", async () => {
    const { connection, ws } = await establishedQuietly();
    connection.notify(TYPING, ["lobby", 3], { meta: { trace: "t1" } });
    const sent = ws.sentOn.filter(({ frame }) => frame.type === "NOTIFY");
    expect(sent.map(({ frame }) => frame)).toMatchObject([{ meta: new Map([["trace", "t1"]]) }]);
  });

  it("throws INVALID_ARGUMENT nx, sending nothing, for bad metadata, a wrong count or a wrong type", async () => {
    const { connection, ws } = await establishedQuietly();
    const sent = ws.sentOn.length;
    for (const [args, meta] of [
      [["lobby", 3], { Trace: "t1" }],
      [["lobby"], undefined],
      [["lobby", 300], undefined],
    ] as const) {
      const error = statusError(() => connection.notify(TYPING, args, meta === undefined ? {} : { meta }));
      expect([error.code, error.nx]).toEqual([StatusCode.INVALID_ARGUMENT, true]);
    }
    expect(ws.sentOn.length).toBe(sent);
  });

  it("throws INVALID_ARGUMENT nx, sending nothing, for a NOTIFY whose header is above 16 KiB", async () => {
    const { connection, ws } = await establishedQuietly();
    const sent = ws.sent.length;
    const error = statusError(() => connection.notify(TYPING, ["lobby", 3], { meta: { "x-big": "x".repeat(17_000) } }));
    expect([error.code, error.nx, error.message.startsWith("the NOTIFY does not encode"), ws.sent.length]).toEqual([
      StatusCode.INVALID_ARGUMENT,
      true,
      true,
      sent,
    ]);
  });

  it("throws INVALID_ARGUMENT nx, sending nothing, for a NOTIFY above the server's max_frame", async () => {
    const { connection, ws } = await establishedQuietly({ limits: { ...welcome().limits, maxFrame: 65_536n } });
    const sent = ws.sent.length;
    const error = statusError(() => connection.notify(TYPING, ["x".repeat(70_000), 3]));
    expect([error.code, error.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
  });

  it("throws INVALID_ARGUMENT nx, sending nothing, for an any argument holding bytes on a json session", async () => {
    const { connection, ws } = await establishedQuietly({ codec: "json" }, { codecs: ["json"] });
    const sent = ws.sent.length;
    const blob: NotifySignature = { method: "chat/blob", params: ["any"], types: {} };
    const error = statusError(() => connection.notify(blob, [{ kind: "bytes", value: new Uint8Array([1]) }]));
    expect([error.code, error.nx, ws.sent.length]).toEqual([StatusCode.INVALID_ARGUMENT, true, sent]);
  });

  it("sends an argument nested 15 deep and throws INVALID_ARGUMENT nx, sending nothing, at 16", async () => {
    const { connection, ws } = await establishedQuietly();
    const [fifteen, sixteen] = [nestedLists(15), nestedLists(16)];
    connection.notify({ method: "chat/deep", params: [fifteen.type], types: {} }, [fifteen.value]);
    const data = hexToBytes(`${"81".repeat(16)}01`);
    expect(ws.sentOn.filter(({ frame }) => frame.type === "NOTIFY")).toEqual([
      { stream: 0, frame: { type: "NOTIFY", method: "chat/deep", data } },
    ]);
    const sent = ws.sentOn.length;
    const deeper: NotifySignature = { method: "chat/deep", params: [sixteen.type], types: {} };
    const error = statusError(() => connection.notify(deeper, [sixteen.value]));
    expect([error.code, error.nx, error.message, ws.sentOn.length]).toEqual([
      StatusCode.INVALID_ARGUMENT,
      true,
      `the arguments do not encode: nesting is deeper than 16 at $${"[0]".repeat(16)}`,
      sent,
    ]);
  });

  it("sends an any argument holding 16 tags and throws INVALID_ARGUMENT nx, sending nothing, at 17", async () => {
    const { connection, ws } = await establishedQuietly();
    const signature: NotifySignature = { method: "chat/tagged", params: ["any"], types: {} };
    connection.notify(signature, [tagged(16)]);
    const data = hexToBytes(`81${"c5".repeat(16)}01`);
    expect(ws.sentOn.filter(({ frame }) => frame.type === "NOTIFY")).toEqual([
      { stream: 0, frame: { type: "NOTIFY", method: "chat/tagged", data } },
    ]);
    const sent = ws.sentOn.length;
    const error = statusError(() => connection.notify(signature, [tagged(17)]));
    expect([error.code, error.nx, error.message, ws.sentOn.length]).toEqual([
      StatusCode.INVALID_ARGUMENT,
      true,
      "the arguments do not encode: a path of 17 tags is more than 16 at $[0]",
      sent,
    ]);
  });

  it("throws UNIMPLEMENTED nx, sending nothing, while resume is granted", async () => {
    const resume = { caps: ["resume"], token: new Uint8Array(16).fill(1), resumeWindow: 30_000n };
    const { connection, ws } = await establishedQuietly(resume, { caps: ["resume"] });
    const sent = ws.sent.length;
    const error = statusError(() => connection.notify(TYPING, ["lobby", 3]));
    expect([error.code, error.nx, ws.sent.length]).toEqual([StatusCode.UNIMPLEMENTED, true, sent]);
  });

  it("throws UNAVAILABLE nx once the session has ended", async () => {
    const { connection, ws } = await establishedQuietly();
    ws.receive({ type: "CLOSE", code: 7n });
    const error = statusError(() => connection.notify(TYPING, ["lobby", 3]));
    expect([error.code, error.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
  });

  it("throws UNAVAILABLE nx, sending nothing, when a metadata or argument getter closes the connection", async () => {
    const MOVED: NotifySignature = {
      method: "chat/moved",
      params: [{ ref: "Point" }],
      types: { Point: { struct: { fields: [{ name: "x", type: "u32" }] } } },
    };
    const byMeta = await establishedQuietly();
    const meta = {
      get trace() {
        void byMeta.connection.close();
        return "t1";
      },
    };
    const metaError = statusError(() => byMeta.connection.notify(MOVED, [{ x: 1 }], { meta }));
    expect([metaError.code, metaError.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
    expect(byMeta.ws.sent.map((frame) => frame.type)).toEqual(["HELLO", "CLOSE"]);

    const byArgument = await establishedQuietly();
    const point = {
      get x() {
        void byArgument.connection.close();
        return 1;
      },
    };
    const argumentError = statusError(() => byArgument.connection.notify(MOVED, [point]));
    expect([argumentError.code, argumentError.nx]).toEqual([StatusCode.UNAVAILABLE, true]);
    expect(byArgument.ws.sent.map((frame) => frame.type)).toEqual(["HELLO", "CLOSE"]);
  });
});
