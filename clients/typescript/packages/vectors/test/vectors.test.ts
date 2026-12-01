import { describe, expect, it } from "vitest";
import { decode, encode, same } from "../src/cbor.js";
import { type Diag, hexToBytes, parse, patternCount, refs } from "../src/diag.js";
import { files } from "../src/files.js";
import { render } from "../src/json.js";
import { straySends } from "../src/scripts.js";

type Json = Record<string, unknown>;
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

const CBOR_ENCODE_REFUSALS: Readonly<Record<string, (d: Diag) => boolean>> = {
  "reserved simple value": holdsSimpleWithoutCborForm,
  "duplicate key": holdsDuplicateKey,
};

describe("cbor encode case checks", () => {
  it("find the value each reason names, and only that one", () => {
    const duplicate = CBOR_ENCODE_REFUSALS["duplicate key"] as (d: Diag) => boolean;
    expect(duplicate(parse('[1, {2: 32({[3]: 1, [3]: 2})}]'))).toBe(true);
    for (const text of ['{"a": 1, "b": 1}', '{1: 2, "1": 2}', "simple(20)"]) {
      expect(duplicate(parse(text)), text).toBe(false);
    }
    const simple = CBOR_ENCODE_REFUSALS["reserved simple value"] as (d: Diag) => boolean;
    expect(simple(parse('{"a": 1, "a": 2}'))).toBe(false);
  });
});

describe("codec vectors", () => {
  for (const { ctx, c, types } of cases("codecs")) {
    it(ctx, () => {
      if (typeof c.json === "string" && c.error === undefined) expect(() => JSON.parse(c.json as string)).not.toThrow();
      const hasValue = typeof c.value === "string";
      const hasError = c.error !== undefined;
      const hasBytes = c.cbor !== undefined || c.json !== undefined;
      if (c.direction === "encode" && hasValue && hasError && !hasBytes) {
        const value = parse(c.value as string);
        const codec = (c.error as Json).codec;
        if (codec === "cbor") {
          const holds = CBOR_ENCODE_REFUSALS[(c.error as Json).reason as string];
          expect(holds, "unknown cbor encode reason").toBeDefined();
          expect(holds?.(value), "cbor encode case holds a value with a cbor form").toBe(true);
          return;
        }
        expect(codec, "unknown encode codec").toBe("json");
        const written = () => render(c.type as string | Json, value, types);
        expect(written, "json oracle writes a value with no json form").toThrow();
        return;
      }
      const decodeError = c.direction === "decode" && !hasValue && hasError;
      const withValue = (c.direction === "both" || c.direction === "decode") && hasValue && !hasError;
      expect(hasBytes && (decodeError || withValue), "unknown case shape").toBe(true);
      if (typeof c.value !== "string" || typeof c.cbor !== "string") return;
      const expected = parse(c.value);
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
 * Walks one item and returns how a decoder identifies it as a map key: integers by value, text and
 * byte strings by content, anything else by its encoded bytes.
 */
function cborItem(bytes: Uint8Array, r: { pos: number }): string {
  const start = r.pos;
  const [major, info, argument] = cborHead(bytes, r);
  if (info === 31) throw new HeaderError(major >= 2 && major <= 5 ? "indefinite_length" : "malformed");
  if (major === 6) throw new HeaderError("tag");
  if (major === 7 && info === 24 && argument < 32n) throw new HeaderError("malformed");
  if (major === 0 || major === 1) return `${major}:${argument}`;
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
    return `${major}:${[...content].join(",")}`;
  }
  if (major === 4) {
    for (let i = 0n; i < argument; i++) cborItem(bytes, r);
  }
  if (major === 5) {
    const keys = new Set<string>();
    for (let i = 0n; i < argument; i++) {
      const key = cborItem(bytes, r);
      if (keys.has(key)) throw new HeaderError("duplicate_key");
      keys.add(key);
      cborItem(bytes, r);
    }
  }
  return `raw:${[...bytes.slice(start, r.pos)].join(",")}`;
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
    if (typeof handler.returns !== "string") continue;
    try {
      if (patternCount(parse(handler.returns)) > 0) problems.push(`${method} returns a pattern`);
    } catch (error) {
      problems.push(`${method} returns: ${String(error)}`);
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

  it("refuse an answer sent more than once through repeat", () => {
    const steps = [
      { expect: { stream: 1, type: 16 } },
      { send: { stream: 1, type: 19, repeat: 2 } },
      { expect: { stream: 3, type: 16 } },
      { send: { stream: 3, type: 20, repeat: 1 } },
    ];
    expect(straySends(steps)).toEqual([1]);
  });

  it("refuse a send on a server stream before its CALL", () => {
    const steps = [
      { send: { stream: 0, type: 1 } },
      { send: { stream: 1, type: 19 } },
      { expect: { stream: 1, type: 16 } },
      { send: { stream: 1, type: 19 } },
      { send: { stream: 3, type: 20 } },
      { close_transport: {} },
    ];
    expect(straySends(steps)).toEqual([1, 4]);
  });

  it("refuse a second answer on a server stream", () => {
    const steps = [
      { expect: { stream: 1, type: 16 } },
      { send: { stream: 1, type: 19 } },
      { send: { stream: 1, type: 20 } },
      { expect: { stream: 3, type: 16 } },
      { send: { stream: 3, type: 20 } },
      { send: { stream: 3, type: 19 } },
    ];
    expect(straySends(steps)).toEqual([2, 5]);
  });

  it("refuse an answer to a CALL on a used or lower server stream or of an earlier transport", () => {
    const steps = [
      { expect: { stream: 3, type: 16 } },
      { send: { stream: 3, type: 19 } },
      { expect: { stream: 3, type: 16 } },
      { send: { stream: 3, type: 19 } },
      { expect: { stream: 1, type: 16 } },
      { send: { stream: 1, type: 19 } },
      { close_transport: {} },
      { expect: { stream: 1, type: 16 } },
      { send: { stream: 1, type: 20 } },
      { expect: { stream: 3, type: 16 } },
      { close_transport: {} },
      { send: { stream: 3, type: 19 } },
    ];
    expect(straySends(steps)).toEqual([3, 5, 11]);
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
      const rule = "a send on a server stream answers a CALL expected before it";
      if (client) expect(straySends(steps), `${ctx}: ${rule}`).toEqual([]);
      steps.forEach((step, i) => {
        const [verb, body] = Object.entries(step)[0] as [string, Json];
        if (verb !== "send" && verb !== "expect") return;
        const where = `${ctx} step ${i}`;
        const named = Number.isSafeInteger(body.stream) && (body.stream as number) >= 0;
        expect(named, `${where}: ${verb} names its stream`).toBe(true);
        if (client) expect(body.capture, `${where}: a client script captures nothing`).toBeUndefined();
        const call = client && verb === "send" && body.type === 16;
        for (const key of ["header", "data"] as const) {
          const text = body[key];
          if (typeof text !== "string") continue;
          const d: Diag = parse(text);
          if (verb === concrete) expect(patternCount(d), `${where}: ${verb} uses * or ...`).toBe(refs(d).length);
          if (call) expect(patternCount(d), `${where}: a CALL send is concrete`).toBe(0);
          if (client) expect(refs(d), `${where}: a client script uses no $name`).toEqual([]);
          for (const name of refs(d)) expect(captured.has(name), `${where}: $${name} before capture`).toBe(true);
        }
        if (body.capture) Object.keys(body.capture as Json).forEach((k) => captured.add(k));
      });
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
