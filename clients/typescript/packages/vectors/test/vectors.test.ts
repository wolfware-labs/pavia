import { describe, expect, it } from "vitest";
import { decode, encode, same } from "../src/cbor.js";
import { type Diag, hexToBytes, parse, patternCount, refs } from "../src/diag.js";
import { files } from "../src/files.js";
import { render } from "../src/json.js";
import { sendProblems } from "../src/scripts.js";

type Json = Record<string, unknown>;

const send = (stream: number, type: number) => ({ send: { stream, type } });
const repeat = (step: { send: Json }, times: number) => ({ send: { ...step.send, repeat: times } });
const call = (stream: number, shape: number) => ({ send: { stream, type: 16, header: `{2: "a/b", 5: ${shape}}` } });
const expectFrame = (stream: number, type: number) => ({ expect: { stream, type } });
const expectCall = (stream: number) => expectFrame(stream, 16);
const expectShaped = (stream: number, shape: number) => ({
  expect: { stream, type: 16, header: `{2: "a/b", 5: ${shape}}` },
});
const item = (stream: number) => send(stream, 17);
const end = (stream: number) => send(stream, 18);
const cancel = (stream: number) => send(stream, 21);
const credit = (stream: number) => send(stream, 22);
const close = { close_transport: {} };

/**
 * The client-script cases of the send rule, each with the indexes of the steps it refuses; the Rust suite holds
 * the same list.
 */
const SEND_CASES: [string, Json[], number[]][] = [
  [
    "a CREDIT send without a server-stream or bidi CALL before it",
    [credit(2), call(2, 0), credit(2), call(4, 1), credit(4), credit(6), close, credit(2)],
    [0, 2, 5, 7],
  ],
  ["a CREDIT send on a bidi stream but not on a client stream", [call(2, 3), credit(2), call(4, 2), credit(4)], [3]],
  [
    "an ITEM or END send without a client-stream or bidi CALL before it",
    [
      item(2),
      end(2),
      call(2, 0),
      item(2),
      call(4, 1),
      end(4),
      call(6, 2),
      item(6),
      end(6),
      call(8, 3),
      item(8),
      end(8),
      item(10),
      close,
      item(6),
      end(8),
    ],
    [0, 1, 3, 5, 12, 14, 15],
  ],
  [
    "a CALL, END or CANCEL send with repeat above 1",
    [
      repeat(call(2, 3), 2),
      repeat(item(2), 2),
      repeat(credit(2), 2),
      repeat(end(2), 2),
      repeat(cancel(2), 2),
      repeat(call(4, 2), 1),
      repeat(end(4), 1),
      repeat(cancel(4), 1),
      { expect: { stream: 6, type: 18, repeat: 2 } },
    ],
    [0, 3, 4],
  ],
  [
    "a second END or CANCEL send on one stream of the transport",
    [
      call(2, 2),
      end(2),
      end(2),
      cancel(2),
      cancel(2),
      call(4, 3),
      end(4),
      cancel(4),
      { expect: { stream: 6, type: 18 } },
      close,
      call(2, 2),
      end(2),
      cancel(2),
    ],
    [2, 4],
  ],
  ["a send after the CANCEL on its stream", [call(2, 3), cancel(2), end(2), item(2), credit(2)], [2, 3, 4]],
  [
    "a CALL send on a stream other than the next client stream of the transport",
    [call(2, 0), call(2, 0), call(6, 0), call(4, 0), close, call(2, 0), call(4, 0), call(3, 0)],
    [1, 2, 7],
  ],
  [
    "a send after the server ended the call",
    [
      call(2, 0),
      expectFrame(2, 19),
      cancel(2),
      call(4, 0),
      expectFrame(4, 20),
      cancel(4),
      call(6, 1),
      expectFrame(6, 18),
      cancel(6),
      call(8, 1),
      expectFrame(8, 18),
      credit(8),
      call(10, 2),
      expectFrame(10, 19),
      item(10),
    ],
    [2, 5, 8, 11, 14],
  ],
  ["a CREDIT or CANCEL send after a bidi callee's END", [call(2, 3), expectFrame(2, 18), credit(2), cancel(2)], []],
  [
    "a CREDIT or CANCEL send once both ENDs of a bidi stream are in, in either order",
    [
      call(2, 3),
      end(2),
      expectFrame(2, 18),
      cancel(2),
      call(4, 3),
      item(4),
      expectFrame(4, 18),
      end(4),
      credit(4),
      cancel(4),
    ],
    [3, 8, 9],
  ],
  ["a frame a client does not send on the stream", [call(2, 0), send(2, 19), expectCall(1), send(1, 21)], [1, 3]],
  [
    "a server-stream send before its CALL",
    [send(0, 1), send(1, 19), expectCall(1), send(1, 19), send(3, 20), close],
    [1, 4],
  ],
  [
    "an answer sent more than once through repeat",
    [expectCall(1), repeat(send(1, 19), 2), expectCall(3), repeat(send(3, 20), 1)],
    [1],
  ],
  [
    "a second answer on a server stream",
    [expectCall(1), send(1, 19), send(1, 20), expectCall(3), send(3, 20), send(3, 19)],
    [2, 5],
  ],
  [
    "an answer to a CALL on a used or lower server stream or of an earlier transport",
    [
      expectCall(3),
      send(3, 19),
      expectCall(3),
      send(3, 19),
      expectCall(1),
      send(1, 19),
      close,
      expectCall(1),
      send(1, 20),
      expectCall(3),
      close,
      send(3, 19),
    ],
    [3, 5, 11],
  ],
  [
    "an ITEM, END or CREDIT send on a server stream whose shape does not take it, or a RESULT on a server stream",
    [
      expectShaped(1, 0),
      item(1),
      end(1),
      credit(1),
      expectShaped(3, 1),
      credit(3),
      send(3, 19),
      expectShaped(5, 2),
      item(5),
      end(5),
    ],
    [1, 2, 3, 5, 6, 8, 9],
  ],
  [
    "the callee's ITEMs and END on a server stream, then nothing",
    [expectShaped(1, 1), item(1), item(1), end(1), item(1), send(1, 20)],
    [4, 5],
  ],
  [
    "a callee's CREDITs on a client-stream call until its RESULT",
    [expectShaped(1, 2), credit(1), credit(1), send(1, 19), credit(1), send(1, 19)],
    [4, 5],
  ],
  [
    "a bidi callee's ITEM, CREDIT and END, and its ERROR, ended by both ENDs or the answer",
    [
      expectShaped(1, 3),
      item(1),
      credit(1),
      end(1),
      credit(1),
      expectFrame(1, 18),
      credit(1),
      item(1),
      expectShaped(3, 3),
      item(3),
      send(3, 20),
      item(3),
    ],
    [6, 7, 11],
  ],
  [
    "integral floats read as integers",
    JSON.parse(
      '[{"send": {"stream": 2.0, "type": 16.0, "header": "{2: \\"a/b\\", 5: 2}", "repeat": 1.0}},' +
        ' {"send": {"stream": 2.0, "type": 18.0, "repeat": 1.0}}]',
    ) as Json[],
    [],
  ],
];
type Case = { ctx: string; c: Json; types: Record<string, string | Json>; client: boolean };

function cases(kind: string): Case[] {
  const seen = new Set<string>();
  const out: Case[] = [];
  for (const { file, doc } of files(kind)) {
    expect(doc.group, `${kind}/${file}: group`).toBe(file.replace(/\.json$/, ""));
    for (const c of doc.cases as Json[]) {
      const id = c.id as string;
      expect(seen.has(id), `${kind}: duplicate id ${id}`).toBe(false);
      seen.add(id);
      const types = (doc.types ?? {}) as Record<string, string | Json>;
      out.push({ ctx: `${kind}/${file}#${id}`, c, types, client: doc.runner === "client" });
    }
  }
  expect(out.length).toBeGreaterThan(0);
  return out;
}

function varint(n: number): number[] {
  if (n < 0x40) return [n];
  if (n < 0x4000) return [0x40 | (n >> 8), n & 0xff];
  if (n < 0x40000000) return [0x80 | (n >>> 24), (n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff];
  throw new Error("varint too large for a test frame");
}

function readVarint(b: Uint8Array, pos: number): [number, number] {
  const first = b[pos] ?? 0;
  const len = 1 << (first >> 6);
  let v = first & 0x3f;
  for (let i = 1; i < len; i++) v = v * 256 + (b[pos + i] ?? 0);
  return [v, pos + len];
}

/** Bytes of one frame from its decoded form (spec 5.2, and 5.4 for the stream ID). */
function frameBytes(f: Json, binding: string): number[] {
  const header = typeof f.header === "string" ? [...encode(parse(f.header))] : [];
  let data: number[] = [];
  if (typeof f.data === "string") {
    data = f.codec === "json" ? [...new TextEncoder().encode(f.data)] : [...encode(parse(f.data))];
  } else if (typeof f.data_hex === "string") {
    data = [...hexToBytes(f.data_hex)];
  }
  const payload = [...varint(header.length), ...header, ...data];
  const stream = binding === "ws" ? varint(f.stream as number) : [];
  return [...stream, f.type as number, f.flags as number, ...varint(payload.length), ...payload];
}

/** Header bytes of each frame in `b`, for decode-only cases. */
function frameHeaders(b: Uint8Array, binding: string): Uint8Array[] {
  const out: Uint8Array[] = [];
  let pos = 0;
  while (pos < b.length) {
    if (binding === "ws") pos = readVarint(b, pos)[1];
    const [len, start] = readVarint(b, pos + 2);
    const [hlen, hstart] = readVarint(b, start);
    out.push(b.slice(hstart, hstart + hlen));
    pos = start + len;
  }
  return out;
}

describe("frame vectors", () => {
  for (const { ctx, c } of cases("frames")) {
    const frames = c.frames as Json[] | undefined;
    if (!frames) continue; // error cases
    it(ctx, () => {
      const bytes = hexToBytes(c.hex as string);
      const binding = c.binding as string;
      if (c.direction === "both") {
        expect(frames.flatMap((f) => frameBytes(f, binding))).toEqual([...bytes]);
      } else if (frames.length > 0) {
        const headers = frameHeaders(bytes, binding);
        expect(headers.length).toBe(frames.length);
        frames.forEach((f, i) => {
          if (typeof f.header === "string") {
            expect(same(decode(headers[i] as Uint8Array), parse(f.header))).toBe(true);
          }
        });
      }
    });
  }
});

function holdsSimpleWithoutCborForm(d: Diag): boolean {
  switch (d.kind) {
    case "simple":
      return d.value >= 20 && d.value <= 31;
    case "array":
      return d.items.some(holdsSimpleWithoutCborForm);
    case "map":
      return d.entries.some(([k, v]) => holdsSimpleWithoutCborForm(k) || holdsSimpleWithoutCborForm(v));
    case "tag":
      return holdsSimpleWithoutCborForm(d.value);
    default:
      return false;
  }
}

function holdsDuplicateKey(d: Diag): boolean {
  switch (d.kind) {
    case "array":
      return d.items.some(holdsDuplicateKey);
    case "map":
      return (
        d.entries.some(([key], i) => d.entries.slice(0, i).some(([earlier]) => same(earlier, key))) ||
        d.entries.some(([k, v]) => holdsDuplicateKey(k) || holdsDuplicateKey(v))
      );
    case "tag":
      return holdsDuplicateKey(d.value);
    default:
      return false;
  }
}

/** The depth limit encoders check against, and the least depth every receiver accepts (spec 12.3). */
const DATA_DEPTH = 16;

/** 0000-01-01T00:00:00.000Z and 9999-12-31T23:59:59.999Z, the instants RFC 3339 can write, in ms. */
const MIN_MILLIS = -62_167_219_200_000n;
const MAX_MILLIS = 253_402_300_799_999n;

const INTEGER_RANGES: Readonly<Record<string, readonly [bigint, bigint]>> = {
  u8: [0n, 255n],
  u16: [0n, 65_535n],
  u32: [0n, 4_294_967_295n],
  u64: [0n, 18_446_744_073_709_551_615n],
  i8: [-128n, 127n],
  i16: [-32_768n, 32_767n],
  i32: [-2_147_483_648n, 2_147_483_647n],
  i64: [-9_223_372_036_854_775_808n, 9_223_372_036_854_775_807n],
};

type Types = Record<string, string | Json>;

/** `type` with every `ref` and `alias` followed. */
function resolved(type: string | Json, types: Types): string | Json {
  if (typeof type === "string") return type;
  if (typeof type.ref === "string") {
    const named = types[type.ref];
    if (named === undefined) throw new Error(`unknown type ${type.ref}`);
    return resolved(named, types);
  }
  return type.alias === undefined ? type : resolved(type.alias as string | Json, types);
}

function integerOf(d: Diag): bigint | undefined {
  if (d.kind === "uint") return d.value;
  return d.kind === "nint" ? -1n - d.value : undefined;
}

/**
 * Whether `d` lies outside the primitive `type`: an integer past its range, a float with no exact
 * binary32 form for `f32`, or a timestamp outside 0000-01-01 to 9999-12-31.
 */
function outsideItsType(type: string | Json, d: Diag): boolean {
  if (type === "f32") return d.kind === "float" && Number.isFinite(d.value) && Math.fround(d.value) !== d.value;
  if (type === "timestamp") {
    if (d.kind !== "tag" || d.tag !== 1n) return false;
    const content = d.value;
    let millis: bigint | undefined;
    if (content.kind === "float") {
      const away = Math.sign(content.value) * Math.round(Math.abs(content.value) * 1000);
      millis = Number.isFinite(away) ? BigInt(away) : undefined;
    } else {
      const seconds = integerOf(content);
      millis = seconds === undefined ? undefined : seconds * 1000n;
    }
    return millis === undefined || millis < MIN_MILLIS || millis > MAX_MILLIS;
  }
  const range = typeof type === "string" ? INTEGER_RANGES[type] : undefined;
  const n = integerOf(d);
  return range !== undefined && n !== undefined && (n < range[0] || n > range[1]);
}

/** Whether `d` is a variant of the enum `type`, as a name or a one-entry map, that `type` does not declare. */
function namesAnUndeclaredVariant(type: string | Json, d: Diag): boolean {
  if (typeof type === "string" || type.enum === undefined) return false;
  const variants = (type.enum as { variants: { name: string }[] }).variants;
  const name = d.kind === "map" && d.entries.length === 1 ? (d.entries[0] as [Diag, Diag])[0] : d;
  return name.kind === "text" && variants.every((variant) => variant.name !== name.value);
}

type Refusal = (d: Diag, type: string | Json, types: Types) => boolean;

/**
 * By reason, the codecs an `encode` case may name and the check that its value has no form there.
 * `not json` is checked apart, by the json oracle.
 */
const ENCODE_REFUSALS: Readonly<Record<string, { codecs: readonly string[]; holds: Refusal }>> = {
  "reserved simple value": { codecs: ["cbor"], holds: holdsSimpleWithoutCborForm },
  "duplicate key": { codecs: ["cbor"], holds: holdsDuplicateKey },
  "out of range": { codecs: ["cbor", "json"], holds: (d, type, types) => outsideItsType(resolved(type, types), d) },
  "unknown variant": {
    codecs: ["cbor", "json"],
    holds: (d, type, types) => namesAnUndeclaredVariant(resolved(type, types), d),
  },
  "too deep": { codecs: ["cbor", "json"], holds: (d) => nestsPast(d, DATA_DEPTH) },
};

/** A problem of `value` in `codec` that an `encode` case naming `reason` must not also hold, if any. */
function otherProblem(
  value: Diag,
  type: string | Json,
  types: Types,
  codec: string,
  reason: string,
): string | undefined {
  const others = Object.entries(ENCODE_REFUSALS).filter(
    ([other, { codecs }]) => other !== reason && codecs.includes(codec),
  );
  return others.find(([, refusal]) => refusal.holds(value, type, types))?.[0];
}

/** The diagnostic text of `item` inside `levels` arrays, one in the other. */
function inArrays(levels: number, item = "1"): string {
  return `${"[".repeat(levels)}${item}${"]".repeat(levels)}`;
}

/** The diagnostic text of `item` inside a run of `count` tags 1. */
function inTags(count: number, item = "0"): string {
  return `${"1(".repeat(count)}${item}${")".repeat(count)}`;
}

describe("encode case checks", () => {
  it("find the value each cbor reason names, and only that one", () => {
    const duplicate = ENCODE_REFUSALS["duplicate key"]?.holds as Refusal;
    expect(duplicate(parse('[1, {2: 32({[3]: 1, [3]: 2})}]'), "any", {})).toBe(true);
    for (const text of ['{"a": 1, "b": 1}', '{1: 2, "1": 2}', "simple(20)"]) {
      expect(duplicate(parse(text), "any", {}), text).toBe(false);
    }
    const simple = ENCODE_REFUSALS["reserved simple value"]?.holds as Refusal;
    expect(simple(parse('{"a": 1, "a": 2}'), "any", {})).toBe(false);
  });

  it("find a value outside its type, and only that one", () => {
    const types: Types = {
      Mode: { enum: { variants: [{ name: "Idle" }, { name: "Busy", type: "u8" }], open: true } },
      Small: { alias: "u8" },
    };
    const mode = { ref: "Mode" };
    const table: [string, string | Json, string, boolean][] = [
      ["out of range", "u8", "255", false],
      ["out of range", "u8", "256", true],
      ["out of range", { ref: "Small" }, "256", true],
      ["out of range", "i8", "-128", false],
      ["out of range", "i8", "-129", true],
      ["out of range", "u32", "4294967296", true],
      ["out of range", "u64", "18446744073709551615", false],
      ["out of range", "u64", "-1", true],
      ["out of range", "i64", "-9223372036854775808", false],
      ["out of range", "i64", "-9223372036854775809", true],
      ["out of range", "i64", "9223372036854775808", true],
      ["out of range", "f32", "0.5", false],
      ["out of range", "f32", "NaN", false],
      ["out of range", "f32", "0.1", true],
      ["out of range", "f64", "0.1", false],
      ["out of range", "timestamp", "1(253402300799.999)", false],
      ["out of range", "timestamp", "1(253402300800)", true],
      ["out of range", "timestamp", "1(-62167219200)", false],
      ["out of range", "timestamp", "1(-62167219200.001)", true],
      ["unknown variant", mode, '"Idle"', false],
      ["unknown variant", mode, '{"Busy": 1}', false],
      ["unknown variant", mode, '"Gone"', true],
      ["unknown variant", mode, '{"Gone": 1}', true],
      ["unknown variant", "string", '"Gone"', false],
    ];
    for (const [reason, type, text, outside] of table) {
      const holds = ENCODE_REFUSALS[reason]?.holds as Refusal;
      expect(holds(parse(text), type, types), `${reason} ${JSON.stringify(type)} ${text}`).toBe(outside);
    }
  });

  it("find a value too deep by the spec's count, tags included", () => {
    const holds = ENCODE_REFUSALS["too deep"]?.holds as Refusal;
    const table: [string, boolean][] = [
      [inArrays(16), false],
      [inArrays(17), true],
      [inTags(16), false],
      [inTags(17), true],
      [inTags(1, inArrays(17)), true],
      [inArrays(17, inTags(1)), true],
    ];
    for (const [text, tooDeep] of table) {
      expect(holds(parse(text), "any", {}), text).toBe(tooDeep);
    }
  });

  it("refuse a not json value that is also too deep inside a tag", () => {
    for (const text of [inTags(17), inTags(1, inArrays(17))]) {
      expect(otherProblem(parse(text), "any", {}, "json", "not json"), text).toBe("too deep");
    }
    for (const text of [inTags(16), inTags(1, inArrays(16))]) {
      expect(otherProblem(parse(text), "any", {}, "json", "not json"), text).toBeUndefined();
    }
  });
});

describe("cbor oracle", () => {
  it("encodes and decodes strings as long as a 128 KiB frame holds", () => {
    const text = "a".repeat(131_072);
    const bytes = new Uint8Array(131_072).fill(7);
    for (const value of [{ kind: "text", value: text }, { kind: "bytes", value: bytes }] as Diag[]) {
      const encoded = encode(value);
      expect(encoded.length).toBe(131_077);
      expect(same(decode(encoded), value)).toBe(true);
    }
  });
});

const COST_UNIT = 32;
const UTF8 = new TextEncoder();

/**
 * What a decoder charges for a value at least, by the protocol unit of spec 12.3: 32 for each value, map key and tag,
 * plus the bytes of each text or byte string.
 */
function diagCost(d: Diag): number {
  switch (d.kind) {
    case "text":
      return COST_UNIT + UTF8.encode(d.value).length;
    case "bytes":
      return COST_UNIT + d.value.length;
    case "array":
      return COST_UNIT + d.items.reduce((sum, item) => sum + diagCost(item), 0);
    case "map":
      return COST_UNIT + d.entries.reduce((sum, [key, item]) => sum + diagCost(key) + diagCost(item), 0);
    case "tag":
      return COST_UNIT + diagCost(d.value);
    case "uint":
    case "nint":
    case "float":
    case "bool":
    case "null":
      return COST_UNIT;
    default:
      throw new Error(`${d.kind} has no cost here`);
  }
}

const EXACT_MAP_KEYS = 16;

/**
 * Whether every map in `d`, at any depth, has at most 16 keys, all integers, text or byte strings, so its cost is the
 * protocol unit whatever a receiver keeps to check the keys (spec 12.3).
 */
function exactMaps(d: Diag): boolean {
  switch (d.kind) {
    case "array":
      return d.items.every(exactMaps);
    case "map":
      return (
        d.entries.length <= EXACT_MAP_KEYS &&
        d.entries.every(([key, item]) => ["uint", "nint", "text", "bytes"].includes(key.kind) && exactMaps(item))
      );
    case "tag":
      return exactMaps(d.value);
    default:
      return true;
  }
}

describe("exact maps", () => {
  const map = (keys: Diag[]): Diag => ({
    kind: "map",
    entries: keys.map((key) => [key, { kind: "null" }]),
    open: false,
  });
  const integers = (count: number): Diag[] =>
    Array.from({ length: count }, (_, key) => ({ kind: "uint", value: BigInt(key) }));
  it("stop at 16 keys and at a composite key", () => {
    expect(exactMaps(map(integers(16)))).toBe(true);
    expect(exactMaps(map(integers(17)))).toBe(false);
    expect(exactMaps(map([{ kind: "array", items: [] }]))).toBe(false);
    expect(exactMaps(map([{ kind: "float", value: 1.5 }]))).toBe(false);
    expect(exactMaps(map([{ kind: "text", value: "a" }, { kind: "bytes", value: new Uint8Array([1]) }]))).toBe(true);
    expect(exactMaps({ kind: "array", items: [{ kind: "tag", tag: 1n, value: map(integers(17)) }] })).toBe(false);
  });
});

function jsonCost(v: unknown): number {
  if (typeof v === "string") return COST_UNIT + UTF8.encode(v).length;
  if (Array.isArray(v)) return COST_UNIT + v.reduce((sum: number, item) => sum + jsonCost(item), 0);
  if (v !== null && typeof v === "object") {
    return (
      COST_UNIT +
      Object.entries(v).reduce((sum, [key, item]) => sum + COST_UNIT + UTF8.encode(key).length + jsonCost(item), 0)
    );
  }
  return COST_UNIT;
}

/**
 * A case with `max_decoded` is accepted at exactly the cost of its value and of each input it gives, and a refusal is
 * for going one unit over. The cost is computed here from the diagnostic value and the inputs, as the Rust suite does.
 */
function checkDecodedBudget(c: Json): void {
  const reason = (c.error as Json | undefined)?.reason;
  if (c.max_decoded === undefined) {
    expect(reason, "a refusal for the budget sets max_decoded").not.toBe("over budget");
    return;
  }
  const budget = c.max_decoded as number;
  expect(c.direction, "max_decoded is on decode cases only").toBe("decode");
  if (typeof c.cbor === "string") {
    expect(exactMaps(decode(hexToBytes(c.cbor))), "a max_decoded case has no map outside the exact class").toBe(true);
  }
  if (typeof c.value === "string") {
    expect(exactMaps(parse(c.value)), "the value of a max_decoded case has a map outside the exact class").toBe(true);
  }
  const cbor = typeof c.cbor === "string" ? diagCost(decode(hexToBytes(c.cbor))) : undefined;
  const json = typeof c.json === "string" ? jsonCost(JSON.parse(c.json)) : undefined;
  if (c.error !== undefined) {
    expect(reason, "the refusal is for the budget").toBe("over budget");
    const refused = (c.error as Json).codec === "cbor" ? cbor : json;
    expect(refused, "the refused input costs one more than max_decoded").toBe(budget + 1);
    return;
  }
  expect(diagCost(parse(c.value as string)), "the value costs max_decoded").toBe(budget);
  for (const cost of [cbor, json]) if (cost !== undefined) expect(cost, "an input costs max_decoded").toBe(budget);
}

describe("codec vectors", () => {
  for (const { ctx, c, types } of cases("codecs")) {
    it(ctx, () => {
      checkDecodedBudget(c);
      if (typeof c.json === "string" && c.error === undefined) expect(() => JSON.parse(c.json as string)).not.toThrow();
      const hasValue = typeof c.value === "string";
      const hasError = c.error !== undefined;
      const hasBytes = c.cbor !== undefined || c.json !== undefined;
      if (c.direction === "encode" && hasValue && hasError && !hasBytes) {
        const value = parse(c.value as string);
        const { codec, reason } = c.error as Json;
        expect(["cbor", "json"], "unknown encode codec").toContain(codec);
        const other = otherProblem(value, c.type as string | Json, types, codec as string, reason as string);
        expect(other, `the value is also ${other} in ${codec}`).toBeUndefined();
        if (codec === "json" && reason === "not json") {
          const written = () => render(c.type as string | Json, value, types);
          expect(written, "json oracle writes a value with no json form").toThrow();
          return;
        }
        const refusal = ENCODE_REFUSALS[reason as string];
        expect(refusal?.codecs, `unknown ${codec} encode reason ${reason}`).toContain(codec);
        expect(refusal?.holds(value, c.type as string | Json, types), `the value has a ${codec} form`).toBe(true);
        return;
      }
      const decodeError = c.direction === "decode" && !hasValue && hasError;
      const withValue = (c.direction === "both" || c.direction === "decode") && hasValue && !hasError;
      expect(hasBytes && (decodeError || withValue), "unknown case shape").toBe(true);
      const maxDepth = typeof c.max_depth === "number" ? c.max_depth : DATA_DEPTH;
      if (decodeError) {
        const { codec, reason } = c.error as Json;
        if (reason !== "too deep") return;
        const past =
          codec === "cbor"
            ? nestsPast(decode(hexToBytes(c.cbor as string)), maxDepth)
            : jsonLevels(JSON.parse(c.json as string)) > maxDepth;
        expect(past, "input is within max_depth").toBe(true);
        return;
      }
      const expected = parse(c.value as string);
      expect(nestsPast(expected, maxDepth), "value is above max_depth").toBe(false);
      if (typeof c.cbor !== "string") return;
      const bytes = hexToBytes(c.cbor);
      if (c.direction === "both") {
        expect([...encode(expected)]).toEqual([...bytes]);
        if (typeof c.json === "string") {
          expect(render(c.type as string | Json, expected, types), "json is not the canonical form of value").toBe(c.json);
        }
      }
      if (c.normalizes !== true) expect(same(decode(bytes), expected)).toBe(true);
    });
  }
});

function varintBig(n: bigint): number[] {
  const len = n < 0x40n ? 1 : n < 0x4000n ? 2 : n < 0x40000000n ? 4 : 8;
  const out: number[] = [];
  for (let i = len - 1; i >= 0; i--) out.push(Number((n >> BigInt(8 * i)) & 0xffn));
  out[0] = (out[0] ?? 0) | ((31 - Math.clz32(len)) << 6);
  return out;
}

function readVarintBig(b: Uint8Array): [bigint, number] {
  const first = b[0] ?? 0;
  const len = 1 << (first >> 6);
  let v = BigInt(first & 0x3f);
  for (let i = 1; i < len; i++) v = (v << 8n) | BigInt(b[i] ?? 0);
  return [v, len];
}

describe("varint vectors", () => {
  const MAX = (1n << 62n) - 1n;
  for (const { ctx, c } of cases("varints")) {
    it(ctx, () => {
      const value = typeof c.value === "string" ? BigInt(c.value) : undefined;
      const max = typeof c.max === "string" ? BigInt(c.max) : undefined;
      const bytes = typeof c.hex === "string" ? hexToBytes(c.hex) : undefined;
      if (bytes && c.need_more === true) {
        expect(bytes.length).toBeLessThan(1 << ((bytes[0] ?? 0) >> 6));
      } else if (bytes && value === undefined && max !== undefined) {
        const [v, len] = readVarintBig(bytes);
        expect(len).toBe(bytes.length);
        expect(v > max).toBe(true);
      } else if (bytes && value !== undefined) {
        expect(readVarintBig(bytes)).toEqual([value, bytes.length]);
        if (max !== undefined) expect(value <= max).toBe(true);
        if (c.direction === "both") expect(varintBig(value)).toEqual([...bytes]);
        else expect(varintBig(value)).not.toEqual([...bytes]);
      } else if (value !== undefined) {
        expect(value > MAX).toBe(true);
      } else {
        throw new Error(`${ctx}: unknown case shape`);
      }
    });
  }
});

class HeaderError extends Error {}

/**
 * The first spec 5.4.1 rule a header breaks, apart from the size and depth limits. A walk over the
 * item heads (RFC 8949 section 3) that uses no CBOR library, so it checks the error vectors
 * independently of both the codec in src/cbor.ts and pavia-proto.
 */
function headerError(bytes: Uint8Array): string | undefined {
  const first = bytes[0];
  if (first === undefined) return "malformed";
  if (first === 0xbf) return "indefinite_length";
  if (first >> 5 !== 5) return "not_a_map";
  const r = { pos: 0 };
  try {
    cborItem(bytes, r);
  } catch (e) {
    if (e instanceof HeaderError) return e.message;
    throw e;
  }
  return r.pos < bytes.length ? "trailing_bytes" : undefined;
}

/** Reads one head: major type, additional information and argument. */
function cborHead(bytes: Uint8Array, r: { pos: number }): [number, number, bigint] {
  const byte = bytes[r.pos];
  if (byte === undefined) throw new HeaderError("malformed");
  r.pos += 1;
  const major = byte >> 5;
  const info = byte & 0x1f;
  if (info < 24) return [major, info, BigInt(info)];
  if (info === 31) return [major, info, 0n];
  if (info > 27) throw new HeaderError("malformed");
  const width = 1 << (info - 24);
  if (r.pos + width > bytes.length) throw new HeaderError("malformed");
  let argument = 0n;
  for (let i = 0; i < width; i++) argument = (argument << 8n) | BigInt(bytes[r.pos + i] ?? 0);
  r.pos += width;
  return [major, info, argument];
}

/**
 * Walks one item and returns how a decoder identifies it as a map key (spec 12.3), with its
 * canonical bytes: integers by value, text and byte strings by content, anything else by its
 * canonical bytes, with shortest heads, each float in its shortest exact width and every NaN as
 * f9 7e 00.
 */
function cborItem(bytes: Uint8Array, r: { pos: number }): [string, number[]] {
  const [major, info, argument] = cborHead(bytes, r);
  if (info === 31) throw new HeaderError(major >= 2 && major <= 5 ? "indefinite_length" : "malformed");
  if (major === 6) throw new HeaderError("tag");
  if (major === 7 && info === 24 && argument < 32n) throw new HeaderError("malformed");
  if (major === 0 || major === 1) return [`${major}:${argument}`, cborHeadBytes(major, argument)];
  if (major === 2 || major === 3) {
    if (BigInt(r.pos) + argument > BigInt(bytes.length)) throw new HeaderError("malformed");
    const content = bytes.slice(r.pos, r.pos + Number(argument));
    if (major === 3) {
      try {
        new TextDecoder("utf-8", { fatal: true }).decode(content);
      } catch {
        throw new HeaderError("malformed");
      }
    }
    r.pos += content.length;
    return [`${major}:${[...content].join(",")}`, [...cborHeadBytes(major, BigInt(content.length)), ...content]];
  }
  const canonical: number[] = [];
  if (major === 4) {
    canonical.push(...cborHeadBytes(4, argument));
    for (let i = 0n; i < argument; i++) canonical.push(...cborItem(bytes, r)[1]);
  } else if (major === 5) {
    canonical.push(...cborHeadBytes(5, argument));
    const keys = new Set<string>();
    for (let i = 0n; i < argument; i++) {
      const [key, keyBytes] = cborItem(bytes, r);
      if (keys.has(key)) throw new HeaderError("duplicate_key");
      keys.add(key);
      canonical.push(...keyBytes, ...cborItem(bytes, r)[1]);
    }
  } else if (info >= 25) {
    canonical.push(...canonicalFloat(floatOf(info, argument)));
  } else {
    canonical.push(...cborHeadBytes(7, argument));
  }
  return [`raw:${canonical.join(",")}`, canonical];
}

/** A head in its shortest form (RFC 8949 section 4.2.1). */
function cborHeadBytes(major: number, argument: bigint): number[] {
  if (argument < 24n) return [(major << 5) | Number(argument)];
  const width = argument < 0x100n ? 1 : argument < 0x10000n ? 2 : argument < 0x100000000n ? 4 : 8;
  const out = [(major << 5) | (24 + Math.log2(width))];
  for (let i = width - 1; i >= 0; i--) out.push(Number((argument >> BigInt(8 * i)) & 0xffn));
  return out;
}

/** The value of the float a head with additional information 25, 26 or 27 carries. */
function floatOf(info: number, argument: bigint): number {
  if (info === 25) return halfValue(Number(argument));
  const view = new DataView(new ArrayBuffer(8));
  if (info === 26) {
    view.setUint32(0, Number(argument));
    return view.getFloat32(0);
  }
  view.setBigUint64(0, argument);
  return view.getFloat64(0);
}

/** The value of an IEEE 754 half with bits `half`. */
function halfValue(half: number): number {
  const sign = half & 0x8000 ? -1 : 1;
  const exponent = (half >> 10) & 0x1f;
  const mantissa = half & 0x3ff;
  if (exponent === 0) return sign * mantissa * 2 ** -24;
  if (exponent === 31) return mantissa === 0 ? sign * Infinity : NaN;
  return sign * (1024 + mantissa) * 2 ** (exponent - 25);
}

/** A float in the shortest width that holds it exactly, and every NaN as f9 7e 00. */
function canonicalFloat(x: number): number[] {
  if (Number.isNaN(x)) return [0xf9, 0x7e, 0x00];
  const view = new DataView(new ArrayBuffer(8));
  if (!Object.is(Math.fround(x), x)) {
    view.setFloat64(0, x);
    return [0xfb, ...new Uint8Array(view.buffer)];
  }
  view.setFloat32(0, x);
  const single = view.getUint32(0);
  const half = exactHalf(single);
  if (half !== undefined) return [0xf9, half >> 8, half & 0xff];
  return [0xfa, ...new Uint8Array(view.buffer, 0, 4)];
}

/** The half with the same value as the single (not NaN) with bits `bits`, if one holds it exactly. */
function exactHalf(bits: number): number | undefined {
  const sign = (bits >>> 16) & 0x8000;
  const exponent = (bits >>> 23) & 0xff;
  const mantissa = bits & 0x7fffff;
  if (exponent === 0xff) return sign | 0x7c00;
  if (exponent === 0) return mantissa === 0 ? sign : undefined;
  const unbiased = exponent - 127;
  const full = mantissa | 0x800000;
  if (unbiased >= -14 && unbiased <= 15) {
    return (mantissa & 0x1fff) === 0 ? sign | ((unbiased + 15) << 10) | (mantissa >> 13) : undefined;
  }
  if (unbiased < -24 || unbiased > 15) return undefined;
  const shift = -1 - unbiased;
  return (full & ((1 << shift) - 1)) === 0 ? sign | (full >> shift) : undefined;
}

/**
 * Whether a value nests past a depth limit of `limit` as spec 12.3 counts it: arrays and maps more
 * than `limit` deep, or more than `limit` tags along one path from the root.
 */
function nestsPast(d: Diag, limit: number): boolean {
  return depth(d) > limit || tagsOnAPath(d) > limit;
}

/** The most tags on one path from the root of a value to an item, in one run or spread between arrays and maps. */
function tagsOnAPath(d: Diag): number {
  switch (d.kind) {
    case "tag":
      return 1 + tagsOnAPath(d.value);
    case "array":
      return Math.max(0, ...d.items.map(tagsOnAPath));
    case "map":
      return Math.max(0, ...d.entries.map(([k, v]) => Math.max(tagsOnAPath(k), tagsOnAPath(v))));
    default:
      return 0;
  }
}

/** How deeply a parsed JSON value nests: arrays and objects, the outermost one at level 1. */
function jsonLevels(value: unknown): number {
  if (Array.isArray(value)) return 1 + Math.max(0, ...value.map(jsonLevels));
  if (typeof value === "object" && value !== null) return 1 + Math.max(0, ...Object.values(value).map(jsonLevels));
  return 0;
}

/** Nesting depth as spec 5.4.1 counts it: arrays and maps add one level, tags add none. */
function depth(d: Diag): number {
  switch (d.kind) {
    case "map":
      return 1 + Math.max(0, ...d.entries.map(([k, v]) => Math.max(depth(k), depth(v))));
    case "array":
      return 1 + Math.max(0, ...d.items.map(depth));
    case "tag":
      return depth(d.value);
    default:
      return 0;
  }
}

function compareBytes(a: Uint8Array, b: Uint8Array): number {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    if (a[i] !== b[i]) return (a[i] ?? 0) - (b[i] ?? 0);
  }
  return a.length - b.length;
}

/** The same value with the keys of every map sorted by their encoded bytes (RFC 8949 section 4.2.1). */
function sorted(d: Diag): Diag {
  switch (d.kind) {
    case "map": {
      const entries = d.entries.map(([k, v]): [Diag, Diag] => [sorted(k), sorted(v)]);
      entries.sort(([a], [b]) => compareBytes(encode(a), encode(b)));
      return { ...d, entries };
    }
    case "array":
      return { ...d, items: d.items.map(sorted) };
    case "tag":
      return { ...d, value: sorted(d.value) };
    default:
      return d;
  }
}

describe("header walker", () => {
  it("ids float keys by their canonical bytes", () => {
    const key = (text: string) => cborItem(hexToBytes(text), { pos: 0 })[0];
    for (const [input, canonical] of [
      ["fa 3f 80 00 00", "f9 3c 00"],
      ["fb 3f f0 00 00 00 00 00 00", "f9 3c 00"],
      ["f9 7c 01", "f9 7e 00"],
      ["fa 7f c0 00 00", "f9 7e 00"],
      ["fb 7f f8 00 00 00 00 00 01", "f9 7e 00"],
      ["fb 80 00 00 00 00 00 00 00", "f9 80 00"],
      ["fa 33 80 00 00", "f9 00 01"],
      ["fa 7f 80 00 00", "f9 7c 00"],
      ["fb 3f f1 99 99 a0 00 00 00", "fa 3f 8c cc cd"],
      ["fb 3f b9 99 99 99 99 99 9a", "fb 3f b9 99 99 99 99 99 9a"],
      ["82 fa 3f 80 00 00 18 01", "82 f9 3c 00 01"],
      ["a1 19 00 01 f9 7c 01", "a1 01 f9 7e 00"],
      ["f8 20", "f8 20"],
    ] as const) {
      expect(key(input), input).toBe(`raw:${[...hexToBytes(canonical)].join(",")}`);
    }
    expect(key("18 01"), "an integer key is its value").toBe(key("01"));
  });
});

describe("header vectors", () => {
  for (const { ctx, c } of cases("headers")) {
    it(ctx, () => {
      const bytes = hexToBytes(c.hex as string);
      const maxSize = typeof c.max_size === "number" ? c.max_size : 16 * 1024;
      const maxDepth = typeof c.max_depth === "number" ? c.max_depth : 16;
      if (typeof c.header !== "string") {
        if (c.error === "too_large") expect(bytes.length, "header is within max_size").toBeGreaterThan(maxSize);
        else if (c.error === "too_deep") expect(depth(decode(bytes)), "header is within max_depth").toBeGreaterThan(maxDepth);
        else expect(headerError(bytes), "rule the header breaks").toBe(c.error);
        return;
      }
      expect(headerError(bytes), "header breaks a rule").toBeUndefined();
      const expected = parse(c.header);
      expect(expected.kind, "header is not a map").toBe("map");
      expect(same(decode(bytes), expected), "hex does not decode to header").toBe(true);
      expect(bytes.length, "hex is above max_size").toBeLessThanOrEqual(maxSize);
      expect(depth(expected), "header is above max_depth").toBeLessThanOrEqual(maxDepth);
      const deterministic = [...encode(sorted(expected))];
      if (c.direction === "both") {
        expect([...encode(expected)], "header does not encode to hex").toEqual([...bytes]);
        expect(deterministic, "hex is not in deterministic encoding").toEqual([...bytes]);
      } else {
        expect(deterministic, "a decode-only case is in deterministic encoding").not.toEqual([...bytes]);
      }
    });
  }
});

const CLIENT_ONLY = ["handlers", "disclose_internal_errors", "notify_queue"] as const;

function misplacedClientKeys(c: Json, client: boolean): string[] {
  return client ? [] : CLIENT_ONLY.filter((key) => c[key] !== undefined);
}

const METHOD_PATH = /^[A-Za-z_][A-Za-z0-9_]{0,254}\/[A-Za-z_][A-Za-z0-9_]{0,254}$/;

function handlerProblems(c: Json): string[] {
  const problems: string[] = [];
  for (const [method, handler] of Object.entries((c.handlers ?? {}) as Record<string, Json>)) {
    if (!METHOD_PATH.test(method)) problems.push(`handler ${method} is not a service/method path`);
    const values: [string, unknown][] = [
      ["returns", handler.returns],
      ...((handler.yields ?? []) as unknown[]).map((text): [string, unknown] => ["yields", text]),
    ];
    for (const [field, text] of values) {
      if (typeof text !== "string") continue;
      try {
        if (patternCount(parse(text)) > 0) problems.push(`${method} ${field === "returns" ? "returns" : "yields"} a pattern`);
      } catch (error) {
        problems.push(`${method} ${field}: ${String(error)}`);
      }
    }
  }
  return problems;
}

describe("scripts", () => {
  it("refuse a server script carrying handlers", () => {
    const c = { id: "server-with-handlers", handlers: { "chat/confirm": { kind: "call" } }, steps: [] };
    expect([misplacedClientKeys(c, false), misplacedClientKeys(c, true)]).toEqual([["handlers"], []]);
  });

  it("take a method path as one service and one method", () => {
    const paths = ["chat/confirm", "chat", "a/b/c", "1a/b", "chat/", "/confirm", "chat/con-firm"];
    expect(paths.map((path) => METHOD_PATH.test(path))).toEqual([true, false, false, false, false, false, false]);
  });

  it("take a method path segment of at most 255 bytes", () => {
    const fits = `a${"b".repeat(254)}`;
    const long = `a${"b".repeat(255)}`;
    const paths = [`${fits}/${fits}`, `${long}/confirm`, `chat/${long}`];
    expect(paths.map((path) => METHOD_PATH.test(path))).toEqual([true, false, false]);
  });

  it("refuse a handler with a bad path or a pattern return", () => {
    const c = {
      handlers: {
        chat: { kind: "call", params: [], returns: "true" },
        "chat/confirm": { kind: "call", params: [], returns: "*" },
        "chat/ok": { kind: "call", params: [], returns: "[1, 2]" },
      },
    };
    expect(handlerProblems(c)).toEqual(["handler chat is not a service/method path", "chat/confirm returns a pattern"]);
  });

  it("refuse a stream handler that yields a pattern", () => {
    const c = {
      handlers: {
        "chat/feed": { kind: "server_stream", params: [], yields: ["1", "*", "{1: 2, ...}"] },
        "chat/talk": { kind: "bidi_stream", params: [], yields: ["3"] },
      },
    };
    expect(handlerProblems(c)).toEqual(["chat/feed yields a pattern", "chat/feed yields a pattern"]);
  });

  it("refuse each send case at its steps", () => {
    for (const [name, steps, refused] of SEND_CASES) {
      expect(sendProblems(steps).map(({ step }) => step), name).toEqual(refused);
    }
  });

  it("include client scripts", () => {
    expect(cases("scripts").some((x) => x.client)).toBe(true);
  });
  for (const { ctx, c, client } of cases("scripts")) {
    it(ctx, () => {
      const concrete = client ? "expect" : "send";
      const captured = new Set<string>();
      const steps = c.steps as Json[];
      const hello = steps[0]?.send as Json | undefined;
      if (client) expect(hello?.type, `${ctx}: the first step is a send of HELLO`).toBe(1);
      expect(misplacedClientKeys(c, client), `${ctx}: these belong to client scripts`).toEqual([]);
      expect(handlerProblems(c), `${ctx}: handlers`).toEqual([]);
      steps.forEach((step, i) => {
        const [verb, body] = Object.entries(step)[0] as [string, Json];
        if (verb !== "send" && verb !== "expect") return;
        const where = `${ctx} step ${i}`;
        const named = Number.isSafeInteger(body.stream) && (body.stream as number) >= 0;
        expect(named, `${where}: ${verb} names its stream`).toBe(true);
        if (client) expect(body.capture, `${where}: a client script captures nothing`).toBeUndefined();
        const call = client && verb === "send" && (body.type === 16 || body.type === 17);
        for (const key of ["header", "data"] as const) {
          const text = body[key];
          if (typeof text !== "string") continue;
          const d: Diag = parse(text);
          if (verb === concrete) expect(patternCount(d), `${where}: ${verb} uses * or ...`).toBe(refs(d).length);
          if (call) expect(patternCount(d), `${where}: a CALL or ITEM send is concrete`).toBe(0);
          if (client) expect(refs(d), `${where}: a client script uses no $name`).toEqual([]);
          for (const name of refs(d)) expect(captured.has(name), `${where}: $${name} before capture`).toBe(true);
        }
        if (body.capture) Object.keys(body.capture as Json).forEach((k) => captured.add(k));
      });
      if (client) expect(sendProblems(steps), `${ctx}: the client's send rule`).toEqual([]);
      if (ctx.includes("abuse")) expect(Object.keys(steps.at(-1) ?? {})).toEqual(["expect_close"]);
    });
  }
});

describe("diagnostic notation parser", () => {
  it("parses patterns", () => {
    const d = parse("{13: *, 19: $session, ...}");
    expect(refs(d)).toEqual(["session"]);
    expect(patternCount(d)).toBe(3);
    expect(() => encode(d)).toThrow();
  });
  it("parses simple values", () => {
    expect(parse("simple(16)")).toEqual({ kind: "simple", value: 16 });
    expect(parse("[simple(255)]")).toEqual({ kind: "array", items: [{ kind: "simple", value: 255 }] });
    expect(() => parse("simple(256)")).toThrow();
    expect(() => parse("simple()")).toThrow();
    expect(() => parse("simple(1")).toThrow();
    expect([...encode(parse("simple(16)"))]).toEqual([0xf0]);
    expect([...encode(parse("simple(32)"))]).toEqual([0xf8, 0x20]);
    expect(same(parse("simple(16)"), parse("simple(17)"))).toBe(false);
  });
  it.each(["simple(0)", "simple(19)", "simple(32)", "simple(255)", "undefined"])("round-trips %s", (text) => {
    const d = parse(text);
    expect(same(decode(encode(d)), d)).toBe(true);
  });
  it.each(["simple(24)", "simple(31)"])("refuses the reserved %s", (text) => {
    expect(() => parse(text)).toThrow("reserved");
  });
  it.each([20, 23, 24, 31])("refuses to write simple(%i), which has another form or none", (value) => {
    expect(() => encode({ kind: "simple", value })).toThrow(`simple(${value}) has no cbor form`);
    expect(() => encode({ kind: "array", items: [{ kind: "simple", value }] })).toThrow(`simple(${value})`);
  });
  it.each([
    [0xf8, 0x00],
    [0xf8, 0x1f],
    [0xfc],
    [0xfe],
  ])("refuses to decode the simple value bytes %j", (...bytes) => {
    expect(() => decode(Uint8Array.from(bytes))).toThrow();
  });
  it("parses undefined", () => {
    expect(parse("undefined")).toEqual({ kind: "undefined" });
    expect(parse('{"a": undefined}')).toEqual({
      kind: "map",
      entries: [[{ kind: "text", value: "a" }, { kind: "undefined" }]],
      open: false,
    });
    expect([...encode(parse("undefined"))]).toEqual([0xf7]);
  });
  it("rejects trailing input", () => {
    expect(() => parse("1 2")).toThrow();
    expect(() => parse("[1,")).toThrow();
  });
  it("round-trips the largest integers", () => {
    expect([...encode(parse("18446744073709551615"))]).toEqual([0x1b, ...Array(8).fill(0xff)]);
    expect([...encode(parse("-18446744073709551616"))]).toEqual([0x3b, ...Array(8).fill(0xff)]);
  });
});

describe("json oracle for any", () => {
  it("refuses what json cannot hold", () => {
    expect(() => render("any", parse('{"a": null, "a": null}'), {})).toThrow("twice");
    expect(() => render("any", parse("NaN"), {})).toThrow("no json form");
    expect(render("any", parse('{"a": 1}'), {})).toBe('{"a":1}');
  });
});
