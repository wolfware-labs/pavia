import { describe, expect, it } from "vitest";
import { CloseCode, type CborMap, type CborItem } from "../src/index.js";
import {
  ByteWriter,
  closeCodeFromWire,
  decodeFrame,
  decodeHeader,
  decodeMessage,
  decodeVarint,
  encodeFrame,
  encodeCborItem,
  encodeHeader,
  encodeMessages,
  encodeRawFrame,
  encodeVarint,
  type Frame,
  MAX_FRAME_CEILING,
  MAX_FRAME_FLOOR,
  MAX_VARINT,
  MAX_WINDOW,
  type RawFrame,
  StreamFrameDecoder,
  takeFrame,
  toRawFrame,
  writeRawFrame,
} from "../src/wire/index.js";
import { checkStreamId, refuseLargeFrame } from "../src/wire.js";
import { concat, encodeError, hexToBytes, protocolError } from "./support.js";

const u = (n: number | bigint): CborItem => ({ kind: "uint", value: BigInt(n) });
const t = (value: string): CborItem => ({ kind: "text", value });

function raw(type: number, header: CborMap | undefined, data: number[] = []): RawFrame {
  return { type, flags: 0, header: header ? encodeHeader(header) : new Uint8Array(0), data: Uint8Array.from(data) };
}

describe("varints", () => {
  it("reads a value above 2^32 without truncating it", () => {
    const bytes = encodeVarint(2n ** 32n + 5n);
    expect(decodeVarint(bytes)).toEqual({ kind: "value", value: 2n ** 32n + 5n, length: 8 });
  });

  it("keeps values above 2^53 - 1 exact", () => {
    for (const value of [2n ** 53n, 2n ** 53n + 1n, MAX_VARINT]) {
      expect(decodeVarint(encodeVarint(value))).toEqual({ kind: "value", value, length: 8 });
    }
  });

  it("refuses a value above the caller's limit without reading further", () => {
    expect(decodeVarint(hexToBytes("80 00 40 00 ff"), 0, 16_383n)).toEqual({ kind: "above_max", value: 16_384n, max: 16_383n });
  });

  it("refuses numbers that are not safe integers", () => {
    for (const value of [-1, 1.5, 2 ** 53, Number.NaN]) {
      expect(encodeError(() => encodeVarint(value)).kind).toBe("out_of_range");
    }
    expect(encodeError(() => encodeVarint(-1n)).kind).toBe("out_of_range");
  });
});

describe("frames on the wire", () => {
  const huge = hexToBytes("04 00 c0 00 00 01 00 00 00 05");

  it("refuses a Length of 2^32 + 5 against max_frame", () => {
    expect(protocolError(() => takeFrame(huge, 0, MAX_FRAME_FLOOR)).outcome).toEqual({
      action: "close",
      code: CloseCode.FRAME_TOO_LARGE,
    });
    expect(protocolError(() => decodeMessage(concat([Uint8Array.of(0), huge]), MAX_FRAME_FLOOR)).kind).toBe("frame_too_large");
  });

  it("waits for a Length of 2^32 + 5 under a huge limit instead of reading it as 5", () => {
    expect(takeFrame(huge, 0, Number.MAX_SAFE_INTEGER)).toBeUndefined();
    const decoder = new StreamFrameDecoder(Number.MAX_SAFE_INTEGER);
    decoder.push(huge);
    expect(decoder.next()).toBeUndefined();
    expect(protocolError(() => decoder.finish()).kind).toBe("stream_ended_mid_frame");
  });

  it("refuses a HeaderLength of 2^32 + 5 past the payload", () => {
    const bytes = hexToBytes("01 00 09 c0 00 00 01 00 00 00 05 a0");
    expect(protocolError(() => takeFrame(bytes, 0, MAX_FRAME_FLOOR)).kind).toBe("malformed_header");
  });

  it("refuses a frame Length above max_frame before buffering the payload", () => {
    const decoder = new StreamFrameDecoder(100);
    expect(protocolError(() => decoder.push(hexToBytes("10 00 40 65 00"))).kind).toBe("frame_too_large");
  });

  it("decodes frames fed one byte at a time", () => {
    const frames = [raw(0x04, undefined, [1, 2]), raw(0x10, [[u(2), t("m")], [u(5), u(0)]], [0xf6])];
    const bytes = Uint8Array.from(frames.flatMap((f) => [...encodeRawFrame(f)]));
    const decoder = new StreamFrameDecoder(MAX_FRAME_FLOOR);
    const out: RawFrame[] = [];
    for (const byte of bytes) {
      decoder.push(Uint8Array.of(byte));
      for (let f = decoder.next(); f !== undefined; f = decoder.next()) out.push(f);
    }
    decoder.finish();
    expect(out).toEqual(frames);
  });

  it("reports a stream cut at every offset", () => {
    const bytes = encodeRawFrame(raw(0x10, [[u(2), t("m")], [u(5), u(0)]], [0xf6]));
    for (let cut = 1; cut < bytes.length; cut++) {
      const decoder = new StreamFrameDecoder(MAX_FRAME_FLOOR);
      decoder.push(bytes.subarray(0, cut));
      expect(decoder.next()).toBeUndefined();
      expect(protocolError(() => decoder.finish()).kind).toBe("stream_ended_mid_frame");
    }
  });

  it("keeps the frames it returned when the buffer grows", () => {
    const decoder = new StreamFrameDecoder(MAX_FRAME_FLOOR);
    decoder.push(encodeRawFrame(raw(0x04, undefined, [1, 2, 3])));
    const first = decoder.next();
    decoder.push(encodeRawFrame(raw(0x04, undefined, new Array<number>(500).fill(9))));
    expect([...(first?.data ?? [])]).toEqual([1, 2, 3]);
    expect(decoder.next()?.data.length).toBe(500);
  });
});

describe("WebSocket messages", () => {
  it("refuses text, empty and oversized messages", () => {
    expect(protocolError(() => decodeMessage("hi", MAX_FRAME_FLOOR)).kind).toBe("text_message");
    expect(protocolError(() => decodeMessage(new Uint8Array(0), MAX_FRAME_FLOOR)).kind).toBe("malformed_message");
    const oversized = new Uint8Array(2 * 100 + 1);
    expect(protocolError(() => decodeMessage(oversized, 100)).kind).toBe("message_too_large");
  });

  it("accepts a message of exactly 2 x max_frame", () => {
    const frames = [65_527, 65_529].map((length, i) => ({
      stream: 2 + 2 * i,
      frame: raw(0x11, undefined, new Array<number>(length).fill(i)),
    }));
    const messages = encodeMessages(frames);
    expect(messages.map((m) => m.length)).toEqual([2 * MAX_FRAME_FLOOR]);
    expect(decodeMessage(messages[0] as Uint8Array, MAX_FRAME_FLOOR)).toEqual(frames);
    const longer = Uint8Array.from([...(messages[0] as Uint8Array), 0]);
    expect(protocolError(() => decodeMessage(longer, MAX_FRAME_FLOOR)).kind).toBe("message_too_large");
  });

  it("refuses a partial WsFrame after the last complete one", () => {
    const message = encodeMessages([{ stream: 0, frame: raw(0x04, undefined) }])[0] as Uint8Array;
    for (const extra of [[0x00], [0x00, 0x04], [0x00, 0x04, 0x00], [0x40]]) {
      expect(protocolError(() => decodeMessage(Uint8Array.from([...message, ...extra]), MAX_FRAME_FLOOR)).kind).toBe(
        "leftover_bytes",
      );
    }
  });

  it("refuses stream IDs above 2^53 - 1", () => {
    const frame = encodeRawFrame(raw(0x04, undefined));
    const stream = encodeVarint(2n ** 53n);
    expect(protocolError(() => decodeMessage(Uint8Array.from([...stream, ...frame]), MAX_FRAME_FLOOR)).outcome).toEqual({
      action: "close",
      code: CloseCode.PROTOCOL_ERROR,
    });
    const safe = encodeVarint(BigInt(Number.MAX_SAFE_INTEGER));
    expect(decodeMessage(Uint8Array.from([...safe, ...frame]), MAX_FRAME_FLOOR)[0]?.stream).toBe(Number.MAX_SAFE_INTEGER);
    expect(encodeError(() => encodeMessages([{ stream: 2 ** 53, frame: raw(0x04, undefined) }])).kind).toBe(
      "stream_id_out_of_range",
    );
  });

  it("refuses a raw type or flags that is not a byte", () => {
    for (const frame of [
      { ...raw(0x04, undefined), type: 0x101 },
      { ...raw(0x04, undefined), type: -1 },
      { ...raw(0x04, undefined), type: 1.5 },
      { ...raw(0x04, undefined), flags: 0x100 },
    ]) {
      expect(encodeError(() => encodeRawFrame(frame)).kind).toBe("out_of_range");
      expect(encodeError(() => encodeMessages([{ stream: 0, frame }])).kind).toBe("out_of_range");
    }
    expect([...encodeRawFrame({ ...raw(0xff, undefined), flags: 0xff })].slice(0, 2)).toEqual([0xff, 0xff]);
    expect(encodeError(() => encodeRawFrame({ ...raw(0x04, undefined), type: 0x100 })).message).toBe(
      "frame type 256 is not a byte",
    );
    expect(encodeError(() => encodeRawFrame({ ...raw(0x04, undefined), flags: -1 })).message).toBe(
      "frame flags -1 is not a byte",
    );
    const out = new ByteWriter(16);
    out.byte(7);
    encodeError(() => writeRawFrame(out, { ...raw(0x04, undefined), flags: 0x100 }));
    expect([...out.finish()]).toEqual([7]);
  });

  it("batches frames and splits above 2 x max_frame", () => {
    const small = encodeMessages([
      { stream: 0, frame: raw(0x04, undefined) },
      { stream: 2, frame: raw(0x15, undefined) },
    ]);
    expect(small.map((m) => [...m])).toEqual([[...hexToBytes("00 04 00 01 00 02 15 00 01 00")]]);
    const big = raw(0x11, undefined, new Array<number>(60_000).fill(7));
    const frames = [2, 4, 6].map((stream) => ({ stream, frame: big }));
    const messages = encodeMessages(frames);
    expect(messages.length).toBe(2);
    for (const m of messages) expect(m.length).toBeLessThanOrEqual(2 * MAX_FRAME_FLOOR);
    expect(messages.flatMap((m) => decodeMessage(m, MAX_FRAME_FLOOR))).toEqual(frames);
    expect(encodeError(() => encodeMessages(frames, 100)).kind).toBe("frame_too_large");
  });

  it("accepts a frame at the peer's max_frame and refuses one a byte above it", () => {
    const at = raw(0x11, undefined, new Array<number>(99).fill(7));
    expect(() => refuseLargeFrame(at, 100)).not.toThrow();
    expect(encodeMessages([{ stream: 2, frame: at }], 100)).toHaveLength(1);
    const above = raw(0x11, undefined, new Array<number>(100).fill(7));
    expect(encodeError(() => refuseLargeFrame(above, 100)).kind).toBe("frame_too_large");
    expect(encodeError(() => encodeMessages([{ stream: 2, frame: above }], 100)).kind).toBe("frame_too_large");
  });

  it("accepts a stream ID from 0 to 2^53 - 1 and refuses one that is not a non-negative safe integer", () => {
    for (const stream of [0, -0, 1, 2, Number.MAX_SAFE_INTEGER]) expect(() => checkStreamId(stream)).not.toThrow();
    for (const stream of [-1, -2, 2.5, Number.NaN, Number.POSITIVE_INFINITY, 2 ** 53]) {
      expect(encodeError(() => checkStreamId(stream)), String(stream)).toMatchObject({
        kind: "stream_id_out_of_range",
        message: `stream ID ${stream} is not a non-negative safe integer`,
      });
    }
  });
});

describe("header sections", () => {
  it("refuses a byte string declaring 2^32 + 5 bytes", () => {
    expect(protocolError(() => decodeHeader(hexToBytes("a1 01 5b 00 00 00 01 00 00 00 05 00"))).reason).toBe("malformed");
  });

  it("refuses an array declaring 2^32 items", () => {
    expect(protocolError(() => decodeHeader(hexToBytes("a1 01 9a 00 01 00 00 00 00"))).reason).toBe("malformed");
  });

  it("keeps 64-bit integers exact", () => {
    const header: CborMap = [
      [u(1), u(2n ** 64n - 1n)],
      [u(2), { kind: "nint", value: 2n ** 64n - 1n }],
    ];
    expect(decodeHeader(encodeHeader(header))).toEqual(header);
  });

  it("refuses invalid UTF-8 and keeps a byte order mark", () => {
    expect(protocolError(() => decodeHeader(hexToBytes("a1 01 62 c3 28"))).reason).toBe("malformed");
    expect(decodeHeader(hexToBytes("a1 01 63 ef bb bf"))).toEqual([[u(1), t("﻿")]]);
  });

  it("writes floats in the shortest exact form", () => {
    const cases: [number, string][] = [
      [0, "f9 00 00"],
      [-0, "f9 80 00"],
      [1.5, "f9 3e 00"],
      [65504, "f9 7b ff"],
      [5.960464477539063e-8, "f9 00 01"],
      [Infinity, "f9 7c 00"],
      [Number.NaN, "f9 7e 00"],
      [100000, "fa 47 c3 50 00"],
      [65536, "fa 47 80 00 00"],
      [0.1, "fb 3f b9 99 99 99 99 99 9a"],
    ];
    for (const [x, hex] of cases) {
      const header = encodeHeader([[u(1), { kind: "float", value: x }]]);
      expect([...header.subarray(2)], String(x)).toEqual([...hexToBytes(hex)]);
      expect(decodeHeader(header)).toEqual([[u(1), { kind: "float", value: x }]]);
    }
  });

  it("orders unsigned keys of every head width as their encoded bytes", () => {
    const keys = [65536n, 256n, 24n, 23n, 0n, 255n];
    const header = encodeHeader(keys.map((key) => [u(key), u(0)]));
    expect([...header]).toEqual([...hexToBytes("a6 00 00 17 00 18 18 00 18 ff 00 19 01 00 00 1a 00 01 00 00 00")]);
  });

  it("refuses duplicate keys and reserved or out-of-range simple values on encode", () => {
    expect(encodeError(() => encodeHeader([[u(1), u(0)], [u(1), u(1)]])).kind).toBe("duplicate_key");
    expect(encodeError(() => encodeHeader([[u(1), { kind: "simple", value: 20 }]])).kind).toBe("reserved_simple_value");
    expect(encodeError(() => encodeHeader([[u(1), { kind: "simple", value: 24 }]])).kind).toBe("reserved_simple_value");
    expect(encodeError(() => encodeHeader([[u(1), { kind: "simple", value: 256 }]])).kind).toBe("out_of_range");
  });

  it("refuses header items with a field missing or of the wrong type", () => {
    const one = { kind: "uint", value: 1n } as const;
    for (const header of [
      [[one, { kind: "bool", value: "no" }]],
      [[{ kind: "uint", value: 1 }, one]],
      [[one]],
      [[{ kind: "text", value: 5 }, one]],
      [[one, { kind: "array", items: [{ kind: "nope" }] }]],
    ]) {
      expect(encodeError(() => encodeHeader(header as never)).kind).toBe("invalid_value");
    }
    expect(encodeError(() => encodeCborItem({ kind: "bool", value: "no" } as never)).kind).toBe("invalid_value");
  });

  it("refuses a tag anywhere in a header key, as in its values", () => {
    const tag = { kind: "tag", tag: 1n, item: { kind: "text", value: "k" } } as const;
    const nil = { kind: "null" } as const;
    for (const key of [tag, { kind: "array", items: [tag] }, { kind: "map", entries: [[tag, nil]] }] as const) {
      expect(encodeError(() => encodeHeader([[key, nil]])).kind).toBe("tag_in_header");
    }
    expect(encodeError(() => encodeCborItem(tag)).kind).toBe("tag_in_header");
  });

  it("refuses header limits that bound nothing", () => {
    for (const limits of [
      { maxSize: Number.NaN, maxDepth: 16 },
      { maxSize: 16_384, maxDepth: Number.POSITIVE_INFINITY },
      { maxSize: -1, maxDepth: 16 },
    ]) {
      expect(() => decodeHeader(hexToBytes("a1 01 00"), limits)).toThrow(RangeError);
    }
  });

  it("compares keys of other kinds by the bytes a data section writes for them", () => {
    expect(protocolError(() => decodeHeader(hexToBytes("a2 f5 00 f5 01"))).reason).toBe("duplicate_key");
    const halfAndSingle = hexToBytes("a2 f9 3c 00 00 fa 3f 80 00 00 01");
    expect(protocolError(() => decodeHeader(halfAndSingle)).reason).toBe("duplicate_key");
    expect(decodeHeader(hexToBytes("a2 a2 01 00 02 00 00 a2 02 00 01 00 01"))).toHaveLength(2);
    expect(decodeHeader(hexToBytes("a2 f9 00 00 00 f9 80 00 01"))).toHaveLength(2);
  });

  it("keeps keys of different kinds apart and finds duplicates within each kind", () => {
    expect(decodeHeader(hexToBytes("a6 01 00 21 00 61 31 00 62 65 31 00 41 e1 00 e1 00"))).toHaveLength(6);
    const duplicates = ["a2 01 00 18 01 01", "a2 21 00 38 01 01", "a2 61 31 00 78 01 31 01", "a2 41 01 00 58 01 01 01"];
    for (const map of duplicates) {
      expect(protocolError(() => decodeHeader(hexToBytes(map))).reason).toBe("duplicate_key");
    }
  });
});

function welcome(limits: Partial<Record<"maxCalls" | "maxFrame" | "maxSubs" | "maxDgram" | "window", bigint>>): Frame {
  return {
    type: "WELCOME",
    version: 1n,
    codec: "cbor",
    caps: [],
    session: "s",
    limits: { maxCalls: 100n, maxFrame: 65_536n, maxSubs: 10n, maxDgram: 1_200n, ...limits },
    hb: 15_000n,
    idle: 45_000n,
  };
}

const samples: Frame[] = [
  {
    type: "HELLO",
    versions: [1n],
    codecs: ["cbor", "json"],
    caps: ["calls"],
    limits: { maxFrame: 65_536n, window: 1n << 20n, maxCalls: 8n },
    contract: new Uint8Array(32).fill(7),
    auth: { scheme: "bearer", token: "secret" },
    resume: { token: Uint8Array.of(1, 2), session: "s1", ack: new Map([[0n, 3n]]), lost: [1n] },
    client: { name: "pavia-ts", version: "0.1.0" },
  },
  welcome({ window: 65_536n }),
  { type: "REJECT", code: 3n, msg: "no", retry: 1000n },
  { type: "PING", data: Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8) },
  { type: "PONG", data: new Uint8Array(0) },
  { type: "GOAWAY", code: 7n, msg: "drain", url: "wss://x/rt", retry: 5n },
  { type: "CLOSE", code: 0n, msg: "bye" },
  { type: "AUTH_REFRESH", rid: 1n, auth: { scheme: "bearer", token: Uint8Array.of(9) }, seq: 4n },
  { type: "AUTH_RESULT", rid: 1n, code: 0n, expires: 60_000n, ack: new Map([[1n, 2n]]) },
  { type: "ACK", ack: new Map([[0n, 2n ** 64n - 1n]]) },
  { type: "AUTH_EXPIRING", expires: 30_000n },
  { type: "REQUEST_ERROR", rid: 2n, code: 3n, msg: "bad" },
  {
    type: "CALL",
    method: "chat/send",
    shape: 0n,
    deadline: 5000n,
    meta: new Map([["traceparent", "00-1"]]),
    data: Uint8Array.of(0xf6),
  },
  { type: "ITEM", meta: new Map([["k", Uint8Array.of(1)]]), data: Uint8Array.of(0x01) },
  { type: "END" },
  { type: "RESULT", data: Uint8Array.of(0xf6) },
  { type: "ERROR", code: 13n, msg: "boom", nx: true, data: new Uint8Array(0) },
  { type: "CANCEL" },
  { type: "CREDIT", credit: 65_536n },
  { type: "NOTIFY", method: "n", seq: 1n, data: Uint8Array.of(0x80) },
  { type: "LANE_OPEN", lane: 3n },
  {
    type: "SUBSCRIBE",
    rid: 5n,
    channel: "room",
    since: { epoch: "e", offset: 9n },
    presence: true,
    meta: new Map([["a", "b"]]),
    data: new Uint8Array(0),
  },
  { type: "SUBSCRIBED", rid: 5n, channel: "room", epoch: "e", offset: 10n, recovered: false, data: Uint8Array.of(0xa0) },
  { type: "UNSUBSCRIBE", rid: 6n, channel: "room" },
  { type: "UNSUBSCRIBED", channel: "room", form: { rid: 6n } },
  { type: "UNSUBSCRIBED", channel: "room", form: { code: 2n, msg: "resync" } },
  { type: "PUBLICATION", channel: "room", offset: 11n, data: Uint8Array.of(0x01) },
  { type: "PRESENCE", channel: "room", kind: 1n, data: Uint8Array.of(0x80) },
  { type: "DATAGRAM", key: 1n, seq: 2n, data: Uint8Array.of(0x01) },
  { type: "DGRAM_BIND", key: 1n, name: "pos" },
  { type: "EXTENSION", frameType: 0x80, header: Uint8Array.of(0xa0), data: Uint8Array.of(1, 2) },
];

function wireOf(frame: Frame): RawFrame {
  const decoded = takeFrame(encodeFrame(frame), 0, MAX_FRAME_FLOOR);
  if (decoded === undefined) throw new Error("incomplete frame");
  return decoded.frame;
}

describe("typed frames", () => {
  it("round-trips a frame of every registered type", () => {
    for (const frame of samples) {
      const back = decodeFrame(wireOf(frame));
      expect(back, frame.type).toEqual(frame);
      expect(wireOf(frame).flags).toBe(0);
      const header = wireOf(frame).header;
      if (header.length > 0) expect([...header]).toEqual([...encodeHeader(decodeHeader(header) ?? [])]);
    }
  });

  it("writes a frame with no fields with HeaderLength 0", () => {
    expect([...encodeFrame({ type: "END" })]).toEqual([0x12, 0x00, 0x01, 0x00]);
  });

  it("sorts metadata names by length, then bytes", () => {
    const meta = new Map(["ab", "b", "a"].map((name) => [name, ""]));
    expect([...toRawFrame({ type: "END", meta }).header]).toEqual([...hexToBytes("a1 03 a3 61 61 60 61 62 60 62 61 62 60")]);
  });

  it("refuses limits below the 64 KiB floor on encode", () => {
    const hello: Frame = { type: "HELLO", versions: [1n], codecs: ["cbor"], limits: { maxFrame: 32_768n } };
    expect(encodeError(() => encodeFrame(hello)).kind).toBe("limits_below_floor");
    expect(encodeError(() => encodeFrame(welcome({ window: 65_535n }))).kind).toBe("limits_below_floor");
    expect(encodeError(() => encodeFrame(welcome({ maxFrame: 1_024n }))).kind).toBe("limits_below_floor");
    expect(() => encodeFrame(welcome({ maxFrame: 65_536n, window: 65_536n }))).not.toThrow();
  });

  it("sets the window and max_frame ceilings so max_frame - 1 fits the window", () => {
    expect(MAX_WINDOW).toBe(2n ** 31n - 1n);
    expect(MAX_FRAME_CEILING).toBe(2n ** 31n);
  });

  it("refuses limits above the ceilings and a zero credit on encode", () => {
    const hello = (limits: Record<string, bigint>): Frame => ({
      type: "HELLO",
      versions: [1n],
      codecs: ["cbor"],
      limits,
    });
    expect(encodeError(() => encodeFrame(hello({ window: 2n ** 31n }))).kind).toBe("limits_above_max");
    expect(encodeError(() => encodeFrame(hello({ maxFrame: 2n ** 31n + 1n }))).kind).toBe("limits_above_max");
    expect(encodeError(() => encodeFrame(welcome({ window: 2n ** 31n }))).kind).toBe("limits_above_max");
    expect(encodeError(() => encodeFrame(welcome({ maxFrame: 2n ** 31n + 1n }))).kind).toBe("limits_above_max");
    expect(encodeError(() => encodeFrame({ type: "CREDIT", credit: 0n })).kind).toBe("invalid_field");
    const ceilings = { maxFrame: 2n ** 31n, window: 2n ** 31n - 1n };
    for (const frame of [hello(ceilings), welcome(ceilings), { type: "CREDIT", credit: 1n } as Frame]) {
      expect(decodeFrame(wireOf(frame)), frame.type).toEqual(frame);
    }
  });

  it("refuses a zero credit and limits above the ceilings on decode", () => {
    const closes = { action: "close", code: CloseCode.PROTOCOL_ERROR };
    const credit = { type: 0x16, flags: 0, header: hexToBytes("a1 18 19 00"), data: new Uint8Array(0) };
    expect(protocolError(() => decodeFrame(credit)).outcome).toEqual(closes);
    const header = hexToBytes("a3 0e 81 01 10 81 64 63 62 6f 72 15 a1 18 28 1a 80 00 00 00");
    const hello = { type: 0x01, flags: 0, header, data: new Uint8Array(0) };
    expect(protocolError(() => decodeFrame(hello)).outcome).toEqual(closes);
  });

  it("refuses values the decoder would refuse on encode", () => {
    const extension: Frame = { type: "EXTENSION", frameType: 0x01, header: new Uint8Array(0), data: new Uint8Array(0) };
    for (const frameType of [0x01, 0x7f, 0x100, 128.5]) {
      expect(encodeError(() => encodeFrame({ ...extension, frameType } as Frame)).kind).toBe("not_an_extension_type");
    }
    expect(encodeError(() => encodeFrame({ type: "PING", data: new Uint8Array(9) })).kind).toBe("invalid_field");
    expect(encodeError(() => encodeFrame({ type: "END", meta: new Map([["Trace", "x"]]) })).kind).toBe("invalid_field");
    expect(encodeError(() => encodeFrame({ type: "CREDIT", credit: -1n })).kind).toBe("invalid_field");
    expect(encodeError(() => encodeFrame({ type: "CREDIT", credit: 2n ** 64n })).kind).toBe("invalid_field");
    const hello: Frame = { type: "HELLO", versions: [1n], codecs: ["cbor"], contract: new Uint8Array(31) };
    expect(encodeError(() => encodeFrame(hello)).kind).toBe("invalid_field");
  });

  it("refuses unknown must-understand types and keeps extension frames", () => {
    expect(protocolError(() => decodeFrame(raw(0x7f, undefined))).kind).toBe("frame_type_not_allowed");
    const extension = decodeFrame({ type: 0xfe, flags: 3, header: Uint8Array.of(0xff), data: Uint8Array.of(1) });
    expect(extension).toEqual({ type: "EXTENSION", frameType: 0xfe, header: Uint8Array.of(0xff), data: Uint8Array.of(1) });
  });

  it("ignores unknown header keys and flags", () => {
    const frame = decodeFrame({ ...raw(0x07, [[u(6), u(0)], [u(999), t("x")]]), flags: 0xff });
    expect(frame).toEqual({ type: "CLOSE", code: 0n });
  });

  it("refuses a text key at the top of a header", () => {
    const error = protocolError(() => decodeFrame(raw(0x10, [[t("bad"), u(1)], [u(2), t("m")], [u(5), u(0)]])));
    expect([error.kind, error.reason]).toEqual(["malformed_header", "key_not_unsigned"]);
  });

  it("reports a bad entry of a nested map as its outer key", () => {
    const limits: CborMap = [
      [u(48), u(100)],
      [u(49), u(65_536)],
      [u(50), u(10)],
      [u(51), u(1_200)],
      [t("window"), u(65_536)],
    ];
    const header: CborMap = [
      [u(15), u(1)],
      [u(17), t("cbor")],
      [u(18), { kind: "array", items: [] }],
      [u(19), t("s")],
      [u(21), { kind: "map", entries: limits }],
      [u(22), u(1)],
      [u(23), u(1)],
    ];
    const error = protocolError(() => decodeFrame(raw(0x02, header)));
    expect(error.field).toEqual({ frameType: 0x02, key: 21, problem: "wrong_type", rid: undefined });
    expect(error.outcome).toEqual({ action: "close", code: CloseCode.PROTOCOL_ERROR });
  });

  it("answers a bad control request with REQUEST_ERROR and closes for other frames", () => {
    const subscribe = protocolError(() => decodeFrame(raw(0x30, [[u(1), u(7)]])));
    expect(subscribe.kind).toBe("invalid_control_request_field");
    expect(subscribe.outcome).toEqual({ action: "request_error", rid: 7n, status: 3 });
    const reply = protocolError(() => decodeFrame(raw(0x0c, [[u(1), u(7)]])));
    expect(reply.kind).toBe("invalid_header_field");
    expect(reply.outcome).toEqual({ action: "close", code: CloseCode.PROTOCOL_ERROR });
  });

  it("checks metadata names against [a-z0-9-]", () => {
    const call = (name: string) =>
      raw(0x10, [
        [u(2), t("m")],
        [u(3), { kind: "map", entries: [[t(name), t("v")]] }],
        [u(5), u(0)],
      ]);
    for (const name of ["traceparent", "pavia-idempotency-key", "x-2"]) expect(decodeFrame(call(name)).type).toBe("CALL");
    for (const name of ["", "Trace", "a_b", "a b", "é"]) {
      expect(protocolError(() => decodeFrame(call(name))).field?.key).toBe(3);
    }
    for (const name of [1, 1n, Symbol("x")]) {
      const meta = new Map([[name as never, "v"]]);
      const frame = { type: "CALL", method: "m", shape: 0n, meta, data: new Uint8Array() } as const;
      const refused = encodeError(() => toRawFrame(frame));
      const message = `metadata name of type ${typeof name} is outside [a-z0-9-]`;
      expect([refused.kind, refused.message]).toEqual(["invalid_field", message]);
    }
  });

  it("refuses UNSUBSCRIBED that mixes or lacks its forms", () => {
    const c: [CborItem, CborItem] = [u(9), t("c")];
    const cases: [CborMap, number, string][] = [
      [[c], 6, "missing"],
      [[c, [u(6), u(2)]], 7, "missing"],
      [[c, [u(1), u(4)], [u(6), u(2)], [u(7), t("m")]], 6, "unexpected"],
      [[c, [u(1), u(4)], [u(7), t("m")]], 7, "unexpected"],
    ];
    for (const [header, key, problem] of cases) {
      const error = protocolError(() => decodeFrame(raw(0x33, header)));
      expect([error.field?.key, error.field?.problem]).toEqual([key, problem]);
    }
  });

  it("refuses data on frame types without a data section", () => {
    expect(protocolError(() => decodeFrame(raw(0x12, undefined, [1]))).kind).toBe("unexpected_data_section");
  });

  it("refuses HELLO limits below the floor and accepts them at the floor", () => {
    for (const key of [49, 40]) {
      const hello = (n: number) =>
        raw(0x01, [
          [u(14), { kind: "array", items: [u(1)] }],
          [u(16), { kind: "array", items: [t("cbor")] }],
          [u(21), { kind: "map", entries: [[u(key), u(n)]] }],
        ]);
      expect(decodeFrame(hello(65_536)).type).toBe("HELLO");
      expect(protocolError(() => decodeFrame(hello(65_535))).field?.problem).toBe("out_of_range");
    }
  });
});

describe("close codes", () => {
  it("maps unknown received codes to INTERNAL", () => {
    expect(closeCodeFromWire(1)).toBe(CloseCode.PROTOCOL_ERROR);
    expect(closeCodeFromWire(13n)).toBe(CloseCode.CONTRACT_MISMATCH);
    expect(closeCodeFromWire(14)).toBe(CloseCode.INTERNAL);
    expect(closeCodeFromWire(2n ** 64n)).toBe(CloseCode.INTERNAL);
  });
});

describe("text with a lone surrogate", () => {
  it("is refused rather than rewritten as U+FFFD", () => {
    const header: CborMap = [[{ kind: "uint", value: 1n }, { kind: "text", value: "room-\uD83D" }]];
    expect(encodeError(() => encodeHeader(header)).kind).toBe("lone_surrogate");
    const subscribe = { type: "SUBSCRIBE", rid: 1n, channel: "room-\uD83D", data: new Uint8Array() } as Frame;
    expect(encodeError(() => encodeFrame(subscribe)).kind).toBe("lone_surrogate");
    const close = { type: "CLOSE", code: 0n, msg: "\uDC00" } as Frame;
    expect(encodeError(() => encodeFrame(close)).kind).toBe("lone_surrogate");
  });

  it("does not catch a well-formed surrogate pair", () => {
    const header: CborMap = [[{ kind: "uint", value: 1n }, { kind: "text", value: "😀" }]];
    expect(Array.from(encodeHeader(header), (byte) => byte.toString(16).padStart(2, "0")).join("")).toBe(
      "a10164f09f9880",
    );
  });
});
