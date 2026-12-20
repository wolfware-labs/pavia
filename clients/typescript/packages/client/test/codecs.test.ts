import { runInNewContext } from "node:vm";
import { type Diag, hexToBytes, parse } from "@pavia/vectors/diag";
import { describe, expect, it, vi } from "vitest";
import { type CborItem, type Codec } from "../src/index.js";
import { type ContractType, type Field, type Types } from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, decodeData, decodeHeader, encodeData, encodeHeader } from "../src/wire/index.js";
import { ByteWriter } from "../src/bytes.js";
import { decodeCborItem } from "../src/cbor.js";
import { dataError, encodeError, files, protocolError, value as itemOf } from "./support.js";

interface CodecCase {
  readonly id: string;
  readonly type: ContractType;
  readonly direction: "both" | "decode" | "encode";
  readonly value?: string;
  readonly cbor?: string;
  readonly json?: string;
  readonly error?: { readonly codec: Codec; readonly reason?: string };
  readonly max_depth?: number;
  readonly max_decoded?: number;
}

const ENCODE_KINDS: Readonly<Record<string, string>> = {
  "not json": "not_json",
  "reserved simple value": "reserved_simple_value",
  "duplicate key": "duplicate_key",
  "out of range": "out_of_range",
  "unknown variant": "unknown_variant",
  "too deep": "too_deep",
};

const FILES = files("codecs").map(({ doc }) => doc as unknown as { group: string; types?: Types; cases: CodecCase[] });

const TEXT = new TextEncoder();
const textOf = (bytes: Uint8Array): string => new TextDecoder().decode(bytes);

function hex(bytes: Uint8Array): string {
  return [...bytes].map((b) => b.toString(16).padStart(2, "0")).join(" ");
}

function canonicalHex(text: string): string {
  return hex(hexToBytes(text));
}

function typed(type: ContractType, types: Types, d: Diag): unknown {
  if (typeof type === "string") {
    switch (type) {
      case "unit":
        return null;
      case "any":
        return itemOf(d);
      case "i64":
      case "u64":
        return d.kind === "uint" ? (d as { value: bigint }).value : -1n - (d as { value: bigint }).value;
      case "timestamp": {
        const content = (d as { value: Diag }).value;
        if (content.kind === "float") return new Date(Math.round(content.value * 1000));
        const seconds = content.kind === "uint" ? (content as { value: bigint }).value : -1n - (content as { value: bigint }).value;
        return new Date(Number(seconds * 1000n));
      }
      case "uuid": {
        const h = hex((d as { value: { value: Uint8Array } }).value.value).replaceAll(" ", "");
        return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
      }
      default:
        if (d.kind === "uint") return Number(d.value);
        if (d.kind === "nint") return Number(-1n - d.value);
        return (d as { value: unknown }).value;
    }
  }
  if ("option" in type) return d.kind === "null" ? null : typed(type.option, types, d);
  if ("list" in type) return (d as { items: Diag[] }).items.map((item) => typed(type.list, types, item));
  if ("tuple" in type) return (d as { items: Diag[] }).items.map((item, i) => typed(type.tuple[i] as ContractType, types, item));
  if ("struct" in type) return structOf(type.struct.fields, types, d);
  if ("map" in type) {
    return new Map((d as { entries: [Diag, Diag][] }).entries.map(([k, v]) => [(k as { value: string }).value, typed(type.map, types, v)]));
  }
  const named = types[type.ref];
  if (named === undefined) throw new Error(`no type ${type.ref}`);
  if ("alias" in named) return typed(named.alias, types, d);
  if ("struct" in named) return structOf(named.struct.fields, types, d);
  const entry = d.kind === "text" ? undefined : ((d as { entries: [Diag, Diag][] }).entries[0] as [Diag, Diag]);
  const [name, payload] = entry ?? [d, undefined];
  const kind = (name as { value: string }).value;
  const variant = named.enum.variants.find((v) => v.name === kind);
  if (variant === undefined && named.enum.open === true) return { kind: "Unknown", name: kind };
  if (payload === undefined) return { kind };
  return { kind, value: typed(variant?.type as ContractType, types, payload) };
}

function structOf(fields: readonly Field[], types: Types, d: Diag): Record<string, unknown> {
  const entries = (d as { entries: [Diag, Diag][] }).entries;
  const out: Record<string, unknown> = {};
  for (const field of fields) {
    const entry = entries.find(([k]) => (k as { value: string }).value === field.name);
    out[field.name] = entry === undefined ? null : typed(field.type, types, entry[1]);
  }
  return out;
}

describe("codec vectors", () => {
  for (const file of FILES) {
    const types = file.types ?? {};
    for (const c of file.cases) {
      it(`${file.group}#${c.id}`, () => {
        const hasBytes = c.cbor !== undefined || c.json !== undefined;
        if (c.direction === "encode") {
          const codec = c.error?.codec;
          const shape = [c.value !== undefined, codec === "cbor" || codec === "json", hasBytes];
          expect(shape, "unknown case shape").toEqual([true, true, false]);
          const item = typed(c.type, types, parse(c.value as string));
          const kind = ENCODE_KINDS[c.error?.reason ?? ""];
          expect(kind, `encode reason ${c.error?.reason}`).toBeDefined();
          expect(encodeError(() => encodeData(c.type, types, item, codec as Codec)).kind).toBe(kind);
          return;
        }
        expect(hasBytes && (c.value === undefined) !== (c.error === undefined), "unknown case shape").toBe(true);
        const limits = {
          maxDepth: c.max_depth ?? DEFAULT_DATA_LIMITS.maxDepth,
          maxDecoded: c.max_decoded ?? DEFAULT_DATA_LIMITS.maxDecoded,
        };
        if (c.error !== undefined) {
          const input = c.error.codec === "cbor" ? hexToBytes(c.cbor as string) : TEXT.encode(c.json as string);
          const codec = c.error.codec;
          expect(dataError(() => decodeData(c.type, types, input, codec, limits)).codec).toBe(codec);
          return;
        }
        const expected = typed(c.type, types, parse(c.value as string));
        if (c.cbor !== undefined) {
          expect(decodeData(c.type, types, hexToBytes(c.cbor), "cbor", limits)).toEqual(expected);
          if (c.direction === "both") expect(hex(encodeData(c.type, types, expected, "cbor"))).toBe(canonicalHex(c.cbor));
        }
        if (c.json !== undefined) {
          expect(decodeData(c.type, types, TEXT.encode(c.json), "json", limits)).toEqual(expected);
          if (c.direction === "both") {
            expect(textOf(encodeData(c.type, types, expected, "json"))).toBe(c.json);
          }
        }
      });
    }
  }

  it("covers every case", () => {
    expect(FILES.reduce((n, f) => n + f.cases.length, 0)).toBe(282);
  });
});

const TYPES: Types = {
  Status: {
    enum: { variants: [{ name: "Idle" }, { name: "Busy", type: "u32" }], open: true },
  },
  Closed: { enum: { variants: [{ name: "A" }] } },
  Point: { struct: { fields: [{ name: "x", type: "f64" }, { name: "y", type: "f64" }] } },
  Options: { struct: { fields: [{ name: "lang", type: { option: "string" }, optional: true }] } },
  Loop: { alias: { ref: "Loop" } },
  Nested: { alias: { option: { ref: "Nested" } } },
  PingA: { alias: { option: { ref: "PingB" } } },
  PingB: { alias: { option: { ref: "PingA" } } },
  Twice: { alias: { option: { option: { ref: "Twice" } } } },
  Event: {
    struct: {
      fields: [
        { name: "at", type: { option: "timestamp" }, optional: true },
        { name: "id", type: { option: "uuid" } },
        { name: "extra", type: { option: "any" }, optional: true },
      ],
    },
  },
  Reserved: {
    struct: {
      fields: [
        { name: "__proto__", type: { ref: "Point" } },
        { name: "constructor", type: { option: "string" }, optional: true },
      ],
    },
  },
};

function both(type: ContractType, value: unknown): void {
  for (const codec of ["cbor", "json"] as const) {
    expect(decodeData(type, TYPES, encodeData(type, TYPES, value, codec), codec)).toEqual(value);
  }
}

const json = (text: string): Uint8Array => TEXT.encode(text);
const UUID = "00112233-4455-6677-8899-aabbccddeeff";

describe("typed codec", () => {
  it("takes a Map and a Date made in another realm, and refuses look-alikes", () => {
    const map = runInNewContext('new Map([["a", 1]])') as Map<string, number>;
    const date = runInNewContext("new Date(1000)") as Date;
    for (const codec of ["cbor", "json"] as const) {
      const local = new Map([["a", 1]]);
      expect(encodeData({ map: "u8" }, {}, map, codec)).toEqual(encodeData({ map: "u8" }, {}, local, codec));
      expect(encodeData("timestamp", {}, date, codec)).toEqual(encodeData("timestamp", {}, new Date(1000), codec));
    }
    const fake = (tag: string) => ({ [Symbol.toStringTag]: tag, getTime: () => 1000, entries: () => [].values() });
    expect(encodeError(() => encodeData({ map: "u8" }, {}, fake("Map"), "cbor")).kind).toBe("invalid_value");
    expect(encodeError(() => encodeData("timestamp", {}, fake("Date"), "cbor")).kind).toBe("invalid_value");
  });

  it("maps variants an open enum does not declare to the catch-all, and refuses to encode it", () => {
    expect(decodeData({ ref: "Status" }, TYPES, json('"Gone"'), "json")).toEqual({ kind: "Unknown", name: "Gone" });
    expect(decodeData({ ref: "Status" }, TYPES, json('{"Moved":[1]}'), "json")).toEqual({ kind: "Unknown", name: "Moved" });
    expect(decodeData({ ref: "Status" }, TYPES, hexToBytes("64 47 6f 6e 65"), "cbor")).toEqual({ kind: "Unknown", name: "Gone" });
    expect(encodeError(() => encodeData({ ref: "Status" }, TYPES, { kind: "Unknown", name: "Gone" }, "cbor")).kind).toBe(
      "unknown_variant",
    );
    expect(dataError(() => decodeData({ ref: "Closed" }, TYPES, json('"B"'), "json")).reason).toBe("unknown_variant");
    expect(dataError(() => decodeData({ ref: "Status" }, TYPES, json('{"Idle":1}'), "json")).reason).toBe("unknown_variant");
    expect(dataError(() => decodeData({ ref: "Status" }, TYPES, json('"Busy"'), "json")).reason).toBe("unknown_variant");
    both({ ref: "Status" }, { kind: "Busy", value: 7 });
  });

  it("drops tagged extras and unknown payloads within the parser limits", () => {
    const point = { ref: "Point" };
    for (const input of [
      "a3 61 7a 81 a1 61 61 c5 01 61 78 f9 3c 00 61 79 f9 40 00",
      "a3 63 61 2d 62 c5 01 61 78 f9 3c 00 61 79 f9 40 00",
    ]) {
      expect(decodeData(point, TYPES, hexToBytes(input), "cbor")).toEqual({ x: 1, y: 2 });
    }
    const deep = hexToBytes(`a3 61 7a ${"c5 ".repeat(17)}01 61 78 f9 3c 00 61 79 f9 40 00`);
    expect(dataError(() => decodeData(point, TYPES, deep, "cbor")).reason).toBe("too_deep");
    for (const input of [
      "a1 63 5a 65 64 c5 01",
      "a1 63 5a 65 64 81 c1 01",
      "a1 63 5a 65 64 a1 61 78 d8 25 40",
      "a1 63 5a 65 64 81 01",
    ]) {
      expect(decodeData({ ref: "Status" }, TYPES, hexToBytes(input), "cbor")).toEqual({ kind: "Unknown", name: "Zed" });
    }
  });

  it("accepts fields added by a newer contract in both codecs", () => {
    const old: Types = { Event: { struct: { fields: [] } } };
    const event = { ref: "Event" };
    for (const codec of ["cbor", "json"] as const) {
      const extra = codec === "cbor" ? { kind: "tag", tag: 4n, item: { kind: "null" } } : null;
      const bytes = encodeData(event, TYPES, { at: new Date(0), id: UUID, extra }, codec);
      expect(decodeData(event, old, bytes, codec)).toEqual({});
    }
  });

  it("refuses names outside the name rule in open enums", () => {
    for (const name of ["", "1a", "a-b", "a\nb", "é"]) {
      expect(dataError(() => decodeData({ ref: "Status" }, TYPES, json(JSON.stringify(name)), "json")).reason, name).toBe(
        "unknown_variant",
      );
      const data = json(`{${JSON.stringify(name)}:1}`);
      expect(dataError(() => decodeData({ ref: "Status" }, TYPES, data, "json")).reason, name).toBe("unknown_variant");
    }
    expect(decodeData({ ref: "Status" }, TYPES, json('"_Later2"'), "json")).toEqual({ kind: "Unknown", name: "_Later2" });
    expect(dataError(() => decodeData({ ref: "Status" }, TYPES, json('"A\\n"'), "json")).message).not.toContain("\n");
  });

  it("caps an unknown open-enum name at 255 bytes, the manifest's name limit, and names a missing field", () => {
    const long = "a".repeat(255);
    const status = (input: Uint8Array, codec: Codec): unknown => decodeData({ ref: "Status" }, TYPES, input, codec);
    expect(status(json(JSON.stringify(long)), "json")).toEqual({ kind: "Unknown", name: long });
    for (const name of [`${long}b`, "a".repeat(65_536)]) {
      expect(dataError(() => status(json(JSON.stringify(name)), "json")).reason).toBe("unknown_variant");
      const cbor = encodeData("any", TYPES, { kind: "text", value: name }, "cbor");
      expect(dataError(() => status(cbor, "cbor")).reason).toBe("unknown_variant");
    }
    expect(dataError(() => status(json('{"Zed":1,"Zee":2}'), "json")).reason).toBe("wrong_type");
    for (const codec of ["cbor", "json"] as const) {
      const input = codec === "cbor" ? hexToBytes("81 a1 61 78 f9 3c 00") : json('[{"x":1}]');
      const missing = dataError(() => decodeData({ list: { ref: "Point" } }, TYPES, input, codec));
      expect([missing.reason, missing.path]).toEqual(["missing_field", "$[0].y"]);
    }
  });

  it("does not take a view that only names itself a Uint8Array", () => {
    const shells = [Object.create(Uint8Array.prototype), new Proxy(Uint8Array.of(1), {})];
    for (const shell of shells) {
      for (const codec of ["cbor", "json"] as const) {
        expect(encodeError(() => encodeData("bytes", TYPES, shell, codec)).kind).toBe("invalid_value");
      }
    }
    for (const view of [new Uint16Array([0x0102, 0x0304]), new DataView(new ArrayBuffer(2))]) {
      Object.defineProperty(view, Symbol.toStringTag, { value: "Uint8Array" });
      for (const codec of ["cbor", "json"] as const) {
        expect(encodeError(() => encodeData("bytes", TYPES, view, codec)).kind).toBe("invalid_value");
      }
    }
  });

  it("takes a Uint8Array made in another realm", () => {
    const foreign = runInNewContext("new Uint8Array([1, 2])") as Uint8Array;
    expect(foreign instanceof Uint8Array).toBe(false);
    for (const codec of ["cbor", "json"] as const) {
      const bytes = encodeData("bytes", TYPES, foreign, codec);
      expect([...(decodeData("bytes", TYPES, bytes, codec) as Uint8Array)]).toEqual([1, 2]);
    }
    expect(hex(encodeData("any", TYPES, { kind: "bytes", value: foreign }, "cbor"))).toBe("42 01 02");
    expect(hex(encodeHeader([[{ kind: "uint", value: 1n }, { kind: "bytes", value: foreign }]]))).toBe("a1 01 42 01 02");
    for (const other of [Uint16Array.of(1), new DataView(new ArrayBuffer(2)), runInNewContext("new Uint16Array(1)")]) {
      expect(encodeError(() => encodeData("bytes", TYPES, other, "cbor")).kind).toBe("invalid_value");
    }
  });

  it("sorts json map keys by their UTF-8 bytes, past the BMP too", () => {
    const keys = ["\u{1F600}", "\uFFFF", "\uE000", "a", "\u00e9"];
    const text = textOf(encodeData({ map: "u8" }, TYPES, new Map(keys.map((k, i) => [k, i])), "json"));
    const order = [...keys].sort((x, y) => Buffer.compare(Buffer.from(x), Buffer.from(y)));
    expect(Object.keys(JSON.parse(text) as object)).toEqual(order);
  });

  it("keeps any integers within the 64-bit CBOR range in json", () => {
    const outside = [
      { kind: "uint", value: 2n ** 64n },
      { kind: "nint", value: 2n ** 64n },
      { kind: "uint", value: -1n },
    ];
    for (const item of outside) {
      for (const codec of ["cbor", "json"] as const) {
        expect(encodeError(() => encodeData("any", TYPES, item, codec)).kind).toBe("out_of_range");
      }
    }
    const lowest = encodeData("any", TYPES, { kind: "nint", value: 2n ** 64n - 1n }, "json");
    expect(textOf(lowest)).toBe("-18446744073709551616");
  });

  it("refuses any items with a field missing or of the wrong type", () => {
    const malformed = [
      { kind: "array" },
      { kind: "map", entries: [[{ kind: "null" }]] },
      { kind: "map" },
      { kind: "bool", value: "no" },
      { kind: "uint", value: 1 },
      { kind: "text", value: 5 },
      { kind: "bytes", value: [1] },
      { kind: "float", value: "1" },
      { kind: "tag", tag: 1, item: { kind: "null" } },
      { kind: "tag", tag: 1n },
      { kind: "nope" },
    ];
    for (const codec of ["cbor", "json"] as const) {
      for (const item of [...malformed, { kind: "array", items: malformed.slice(0, 1) }]) {
        const label = JSON.stringify(item, (_, v) => String(v));
        expect(encodeError(() => encodeData("any", TYPES, item, codec)).kind, label).toBe("invalid_value");
      }
    }
  });

  it("reads only own payloads of enum values and places a bad map key", () => {
    const inherited = Object.create({ value: 7 }) as Record<string, unknown>;
    inherited["kind"] = "Busy";
    expect(encodeError(() => encodeData({ ref: "Status" }, TYPES, inherited, "cbor")).kind).toBe("invalid_value");
    const unit = Object.create({ value: 7 }) as Record<string, unknown>;
    unit["kind"] = "Idle";
    expect(hex(encodeData({ ref: "Status" }, TYPES, unit, "cbor"))).toBe("64 49 64 6c 65");
    expect(hex(encodeData({ ref: "Status" }, TYPES, { kind: "Idle", value: undefined }, "cbor"))).toBe("64 49 64 6c 65");
    const kindless = Object.create({ kind: "Idle" }) as Record<string, unknown>;
    expect(encodeError(() => encodeData({ ref: "Status" }, TYPES, kindless, "cbor")).kind).toBe("invalid_value");
    for (const codec of ["cbor", "json"] as const) {
      const bad = encodeError(() => encodeData({ map: "u8" }, TYPES, new Map([["\ud800", 1]]), codec));
      expect([bad.kind, bad.path]).toEqual(["lone_surrogate", '$["\\ud800"]']);
    }
  });

  it("refuses undefined for unit and a depth limit that is not a non-negative integer", () => {
    for (const codec of ["cbor", "json"] as const) {
      expect(encodeError(() => encodeData("unit", TYPES, undefined, codec)).kind).toBe("invalid_value");
      expect(decodeData("unit", TYPES, encodeData("unit", TYPES, null, codec), codec)).toBeNull();
      const one = hexToBytes(codec === "cbor" ? "01" : "31");
      for (const maxDepth of [Number.NaN, Number.POSITIVE_INFINITY, -1, 1.5]) {
        expect(() => decodeData("u8", TYPES, one, codec, { ...DEFAULT_DATA_LIMITS, maxDepth })).toThrow(RangeError);
      }
    }
  });

  it("names the place of a type the table does not hold", () => {
    const type: ContractType = { list: { map: { ref: "Missing" } } };
    const value = [new Map(), new Map([["b", 1]])];
    const encode = encodeError(() => encodeData(type, TYPES, value, "cbor"));
    expect([encode.kind, encode.path]).toEqual(["unknown_type", '$[1]["b"]']);
    const decode = dataError(() => decodeData(type, TYPES, json('[{},{"b":1}]'), "json"));
    expect([decode.reason, decode.path]).toEqual(["unknown_type", '$[1]["b"]']);
  });

  it("refuses a 64 KiB variant name in either codec", () => {
    const name = "A".repeat(65_536);
    const cbor = new Uint8Array(5 + name.length);
    cbor.set([0x7a, 0, 1, 0, 0]);
    cbor.set(json(name), 5);
    for (const codec of ["cbor", "json"] as const) {
      const input = codec === "cbor" ? cbor : json(JSON.stringify(name));
      const error = dataError(() => decodeData({ ref: "Status" }, TYPES, input, codec));
      expect(error.reason).toBe("unknown_variant");
      expect(error.message.length).toBeLessThan(320);
      expect(error.message).toContain(`"${"A".repeat(255)}…"`);
    }
  });

  it("bounds typed map keys by UTF-8 bytes and escapes controls in error paths", () => {
    const prefix = "a".repeat(254);
    for (const codec of ["cbor", "json"] as const) {
      const path = (key: string): string => {
        const input = encodeData({ map: "string" }, TYPES, new Map([[key, "bad"]]), codec);
        return dataError(() => decodeData({ map: "u8" }, TYPES, input, codec)).path;
      };
      const long = path("x".repeat(65_536));
      expect(long.length).toBeLessThan(270);
      expect(long).toBe(`$["${"x".repeat(255)}…"]`);
      expect(path(`${prefix}é`)).toBe(`$["${prefix}…"]`);
      expect(path(`${prefix}x`)).toBe(`$["${prefix}x"]`);
      expect(path("\n\u0085\u2028\u202e")).toBe('$["\\n\\u0085\\u2028\\u202e"]');
    }
  });

  it("refuses invalid UTF-8 in an ignored JSON field", () => {
    const input = Uint8Array.of(...json('{"x":1,"y":2,"z":"'), 0xff, ...json('"}'));
    expect(dataError(() => decodeData({ ref: "Point" }, TYPES, input, "json")).reason).toBe("malformed");
  });

  it("ignores unknown struct fields", () => {
    expect(decodeData({ ref: "Point" }, TYPES, json('{"z":[1,{"a":null}],"x":1,"y":2}'), "json")).toEqual({ x: 1, y: 2 });
    expect(decodeData({ ref: "Point" }, TYPES, hexToBytes("a3 61 7a 80 61 78 f9 3c 00 61 79 f9 40 00"), "cbor")).toEqual({
      x: 1,
      y: 2,
    });
  });

  it("omits optional fields that are null or absent, and writes null for a required option", () => {
    expect(textOf(encodeData({ ref: "Options" }, TYPES, { lang: null }, "json"))).toBe("{}");
    expect(textOf(encodeData({ ref: "Options" }, TYPES, {}, "json"))).toBe("{}");
    expect(hex(encodeData({ option: "string" }, TYPES, undefined, "cbor"))).toBe("f6");
    expect(encodeError(() => encodeData({ ref: "Point" }, TYPES, { x: 1 }, "json")).path).toBe("$.y");
  });

  it("names the place of an error in its path", () => {
    const type: ContractType = { list: { map: { ref: "Point" } } };
    const value = [new Map([["a", { x: 1, y: 2 }]]), new Map([["b", { x: 1, y: "2" }]])];
    expect(encodeError(() => encodeData(type, TYPES, value, "cbor")).path).toBe('$[1]["b"].y');
    expect(dataError(() => decodeData(type, TYPES, json('[{},{"b":{"x":1,"y":"2"}}]'), "json")).path).toBe('$[1]["b"].y');
  });

  it("refuses values a receiver would refuse", () => {
    expect(encodeError(() => encodeData("f32", TYPES, 0.1, "cbor")).kind).toBe("out_of_range");
    expect(encodeError(() => encodeData("f64", TYPES, Number.NaN, "json")).kind).toBe("not_json");
    expect(hex(encodeData("f64", TYPES, Number.NaN, "cbor"))).toBe("f9 7e 00");
    expect(encodeError(() => encodeData("u8", TYPES, 256, "cbor")).kind).toBe("out_of_range");
    expect(encodeError(() => encodeData("u8", TYPES, 1.5, "cbor")).kind).toBe("invalid_value");
    expect(encodeError(() => encodeData("i64", TYPES, 1, "json")).kind).toBe("invalid_value");
    expect(encodeError(() => encodeData("uuid", TYPES, "00112233-4455-6677-8899-AABBCCDDEEFF", "cbor")).kind).toBe(
      "invalid_value",
    );
    expect(encodeError(() => encodeData("timestamp", TYPES, new Date(Number.NaN), "cbor")).kind).toBe("out_of_range");
    expect(encodeError(() => encodeData("timestamp", TYPES, new Date(Date.UTC(10_000, 0)), "json")).kind).toBe(
      "out_of_range",
    );
    expect(encodeError(() => encodeData({ ref: "Missing" }, TYPES, 1, "cbor")).kind).toBe("unknown_type");
    expect(dataError(() => decodeData({ ref: "Missing" }, TYPES, hexToBytes("01"), "cbor")).reason).toBe("unknown_type");
    expect(encodeError(() => encodeData("string", TYPES, "\ud800", "json")).kind).toBe("lone_surrogate");
    expect(encodeError(() => encodeData("any", TYPES, { kind: "bytes", value: new Uint8Array(1) }, "json")).kind).toBe(
      "not_json",
    );
  });

  it("refuses to encode a value nested deeper than 16, whatever depth this side reads", () => {
    let type: ContractType = "u8";
    let value: unknown = 1;
    for (let i = 0; i < 17; i++) {
      type = { list: type };
      value = [value];
    }
    expect(encodeError(() => encodeData(type, TYPES, value, "cbor")).kind).toBe("too_deep");
    expect(encodeError(() => encodeData(type, TYPES, value, "json")).kind).toBe("too_deep");
    const bytes = hexToBytes(`${"81 ".repeat(17)}01`);
    expect(decodeData(type, TYPES, bytes, "cbor", { ...DEFAULT_DATA_LIMITS, maxDepth: 17 })).toEqual(value);
    // @ts-expect-error encodeData takes no depth limit
    expect(encodeError(() => encodeData(type, TYPES, value, "cbor", { maxDepth: 17 })).kind).toBe("too_deep");
  });

  it("checks against 16 even when the exported default limits are changed", () => {
    let type: ContractType = "u8";
    let value: unknown = 1;
    for (let i = 0; i < 17; i++) {
      type = { list: type };
      value = [value];
    }
    const defaults = DEFAULT_DATA_LIMITS as { maxDepth: number };
    for (const changed of [Number.NaN, Number.POSITIVE_INFINITY, 1e9]) {
      defaults.maxDepth = changed;
      try {
        for (const codec of ["cbor", "json"] as const) {
          expect(encodeError(() => encodeData(type, TYPES, value, codec)).kind, `${changed} ${codec}`).toBe("too_deep");
        }
      } finally {
        defaults.maxDepth = 16;
      }
    }
  });

  it("writes timestamps as whole seconds or the narrowest float that keeps the milliseconds", () => {
    expect(hex(encodeData("timestamp", TYPES, new Date(-127_938), "cbor"))).toBe("c1 fa c2 ff e0 42");
    expect(hex(encodeData("timestamp", TYPES, new Date(500), "cbor"))).toBe("c1 f9 38 00");
    expect(hex(encodeData("timestamp", TYPES, new Date(-1000), "cbor"))).toBe("c1 20");
    both("timestamp", new Date(-62_167_219_200_000));
    both("timestamp", new Date(253_402_300_799_999));
    expect(textOf(encodeData("timestamp", TYPES, new Date(-62_167_219_200_000), "json"))).toBe(
      '"0000-01-01T00:00:00.000Z"',
    );
    expect(dataError(() => decodeData("timestamp", TYPES, json('"2025-02-29T00:00:00.000Z"'), "json")).reason).toBe(
      "not_canonical",
    );
  });

  it("keeps any values as CBOR items in both codecs", () => {
    const item = { kind: "map", entries: [[{ kind: "text", value: "b" }, { kind: "float", value: 0.5 }], [{ kind: "text", value: "a" }, { kind: "nint", value: 0n }]] };
    expect(textOf(encodeData("any", TYPES, item, "json"))).toBe('{"b":0.5,"a":-1}');
    both("any", item);
    const tagged = { kind: "tag", tag: 5n, item: { kind: "uint", value: 1n } };
    expect(decodeData("any", TYPES, encodeData("any", TYPES, tagged, "cbor"), "cbor")).toEqual(tagged);
    expect(encodeError(() => encodeData("any", TYPES, tagged, "json")).kind).toBe("not_json");
    expect(dataError(() => decodeData("any", TYPES, json("1e400"), "json")).reason).toBe("out_of_range");
    expect(decodeData("any", TYPES, json("18446744073709551616"), "json")).toEqual({ kind: "float", value: 2 ** 64 });
  });

  it("refuses simple values 20 to 31, which have no cbor form of their own", () => {
    for (const value of [20, 23, 24, 31]) {
      const item = { kind: "simple", value };
      expect(encodeError(() => encodeData("any", TYPES, item, "cbor")).kind, `${value}`).toBe("reserved_simple_value");
    }
    expect(hex(encodeData("any", TYPES, { kind: "simple", value: 19 }, "cbor"))).toBe("f3");
    expect(hex(encodeData("any", TYPES, { kind: "simple", value: 32 }, "cbor"))).toBe("f8 20");
  });

  it("parses JSON strictly", () => {
    for (const text of ["", " ", "NaN", "-Infinity", "[1,]", '{"a":1,}', "01", "1.", ".5", '"\\ud800"', '"\\udc00x"', '"\t"', "\ufeff1", "[1] x", "tru"]) {
      expect(dataError(() => decodeData("any", TYPES, json(text), "json")).reason, text).toBe("malformed");
    }
    expect(dataError(() => decodeData("any", TYPES, Uint8Array.of(0x22, 0xff, 0x22), "json")).reason).toBe("malformed");
    expect(decodeData("string", TYPES, json(' "\\ud83d\\ude00\\/\\u00e9" '), "json")).toBe("😀/é");
    expect(dataError(() => decodeData("any", TYPES, json('{"a":1,"a":1}'), "json")).reason).toBe("duplicate_key");
  });

  it("reads bytes and floats as the codecs allow", () => {
    both("bytes", Uint8Array.of(1, 2, 3, 4, 5));
    both("bytes", Uint8Array.of(0xff));
    expect(dataError(() => decodeData("bytes", TYPES, json('"A"'), "json")).reason).toBe("not_canonical");
    expect(dataError(() => decodeData("bytes", TYPES, json('"A+"'), "json")).reason).toBe("not_canonical");
    expect(decodeData("f32", TYPES, hexToBytes("fb 3f b9 99 99 99 99 99 9a"), "cbor")).toBe(Math.fround(0.1));
    expect(decodeData("f32", TYPES, json("-4.1828256"), "json")).toBe(Math.fround(-4.1828256));
    expect(dataError(() => decodeData("f32", TYPES, json("1e39"), "json")).reason).toBe("out_of_range");
    expect(decodeData("f32", TYPES, json("1e-50"), "json")).toBe(0);
    expect(dataError(() => decodeData("f64", TYPES, json("1e400"), "json")).reason).toBe("out_of_range");
    expect(decodeData("f64", TYPES, json("-0"), "json")).toBe(-0);
    expect(dataError(() => decodeData("f64", TYPES, hexToBytes("01"), "cbor")).reason).toBe("wrong_type");
  });

  it("copies decoded bytes out of the input", () => {
    const input = hexToBytes("42 01 02");
    const bytes = decodeData("bytes", TYPES, input, "cbor") as Uint8Array;
    input[1] = 9;
    expect([...bytes]).toEqual([1, 2]);
  });

  it("checks and caps the depth limit of a raw cbor item as the other decoders do", () => {
    const fail = (reason: string): Error => new Error(reason);
    const nested = (depth: number): Uint8Array => hexToBytes(`${"81 ".repeat(depth - 1)}80`);
    for (const bad of [Number.NaN, -1, 1.5, Number.POSITIVE_INFINITY]) {
      const read = () => decodeCborItem(nested(1), bad, DEFAULT_DATA_LIMITS.maxDecoded, fail);
      expect(read, String(bad)).toThrow(RangeError);
    }
    expect(() => decodeCborItem(nested(127), 1_000_000, DEFAULT_DATA_LIMITS.maxDecoded, fail)).not.toThrow();
    expect(() => decodeCborItem(nested(128), 1_000_000, DEFAULT_DATA_LIMITS.maxDecoded, fail)).toThrow("too_deep");
  });

  it("caps a larger maxDepth at the ceiling of 127", () => {
    const limits = { ...DEFAULT_DATA_LIMITS, maxDepth: 1_000_000 };
    const nested = (depth: number): Uint8Array => hexToBytes(`${"81 ".repeat(depth - 1)}80`);
    expect(() => decodeData("any", TYPES, nested(127), "cbor", limits)).not.toThrow();
    expect(dataError(() => decodeData("any", TYPES, nested(128), "cbor", limits)).reason).toBe("too_deep");
    const deepJson = TEXT.encode(`${"[".repeat(128)}${"]".repeat(128)}`);
    expect(dataError(() => decodeData("any", TYPES, deepJson, "json", limits)).reason).toBe("too_deep");
    const chain = hexToBytes(`${"c5 ".repeat(100_000)}00`);
    expect(dataError(() => decodeData("any", TYPES, chain, "cbor", limits)).reason).toBe("too_deep");
    const header = hexToBytes(`a1 01 ${"81 ".repeat(126)}80`);
    expect(protocolError(() => decodeHeader(header, { maxSize: 16_384, maxDepth: 1_000_000 })).reason).toBe("too_deep");
  });

  it("counts the tags along a path against the depth limit", () => {
    const tags = (n: number): string => "c5 ".repeat(n);
    const decodes = (hex: string): boolean => {
      try {
        decodeData("any", TYPES, hexToBytes(hex), "cbor");
        return true;
      } catch {
        expect(dataError(() => decodeData("any", TYPES, hexToBytes(hex), "cbor")).reason).toBe("too_deep");
        return false;
      }
    };
    expect(decodes(`${tags(16)}00`)).toBe(true);
    expect(decodes(`${tags(17)}00`)).toBe(false);
    expect(decodes(`${tags(100_000)}00`)).toBe(false);
    expect(decodes(`${tags(8)}81 ${tags(8)}00`)).toBe(true);
    expect(decodes(`${tags(8)}81 ${tags(9)}00`)).toBe(false);
    expect(decodes(`${tags(16)}81 ${tags(16)}00`)).toBe(false);
    expect(decodes(`82 ${tags(16)}00 ${tags(16)}00`)).toBe(true);
    expect(decodes(`a1 ${tags(4)}61 6b ${tags(12)}81 c5 f6`)).toBe(true);
    expect(decodes(`${tags(4)}a1 61 6b ${tags(12)}81 c5 f6`)).toBe(false);
    const tagged = (n: number, item: CborItem): CborItem => {
      let value = item;
      for (let i = 0; i < n; i++) value = { kind: "tag", tag: 5n, item: value };
      return value;
    };
    const zero: CborItem = { kind: "uint", value: 0n };
    expect(() => encodeData("any", TYPES, tagged(16, zero), "cbor")).not.toThrow();
    expect(encodeError(() => encodeData("any", TYPES, tagged(17, zero), "cbor")).kind).toBe("too_deep");
    const split = (outer: number, inner: number): CborItem =>
      tagged(outer, { kind: "array", items: [tagged(inner, zero)] });
    expect(() => encodeData("any", TYPES, split(8, 8), "cbor")).not.toThrow();
    expect(encodeError(() => encodeData("any", TYPES, split(8, 9), "cbor")).kind).toBe("too_deep");
  });

  it("names the place of an error a scalar writer finds", () => {
    expect(encodeError(() => encodeData({ ref: "Point" }, TYPES, { x: Number.NaN, y: 1 }, "json")).path).toBe("$.x");
    expect(encodeError(() => encodeData("f64", TYPES, Number.NaN, "json")).path).toBe("$");
    expect(encodeError(() => encodeData({ list: "string" }, TYPES, ["a", "\ud800"], "cbor")).path).toBe("$[1]");
  });

  it("keeps struct fields named like Object.prototype members as own fields", () => {
    for (const codec of ["cbor", "json"] as const) {
      const cbor = "a1 69 5f 5f 70 72 6f 74 6f 5f 5f a2 61 78 f9 3c 00 61 79 f9 40 00";
      const bytes = codec === "json" ? json('{"__proto__":{"x":1,"y":2}}') : hexToBytes(cbor);
      const value = decodeData({ ref: "Reserved" }, TYPES, bytes, codec) as Record<string, unknown>;
      expect(Object.getPrototypeOf(value), codec).toBe(Object.prototype);
      expect(Object.keys(value), codec).toEqual(["__proto__", "constructor"]);
      expect(value["constructor"], codec).toBeNull();
      expect(textOf(encodeData({ ref: "Reserved" }, TYPES, value, "json")), codec).toBe('{"__proto__":{"x":1,"y":2}}');
    }
    const own = Object.fromEntries([["__proto__", { x: 1, y: 2 }]]);
    expect(textOf(encodeData({ ref: "Reserved" }, TYPES, own, "json"))).toBe('{"__proto__":{"x":1,"y":2}}');
    expect(encodeError(() => encodeData({ ref: "Reserved" }, TYPES, {}, "json")).path).toBe("$.__proto__");
  });

  it("refuses an alias that never reaches a type", () => {
    expect(encodeError(() => encodeData({ ref: "Loop" }, TYPES, 1, "cbor")).kind).toBe("unknown_type");
    for (const codec of ["cbor", "json"] as const) {
      const one = hexToBytes(codec === "cbor" ? "01" : "31");
      for (const ref of ["Nested", "PingA", "PingB", "Twice"]) {
        expect(encodeError(() => encodeData({ ref }, TYPES, 5, codec)).kind, ref).toBe("unknown_type");
        expect(dataError(() => decodeData({ ref }, TYPES, one, codec)).reason, ref).toBe("unknown_type");
        const list = hexToBytes(codec === "cbor" ? "81 01" : "5b 31 5d");
        expect(dataError(() => decodeData({ list: { ref } }, TYPES, list, codec)).reason).toBe("unknown_type");
        both({ ref }, null);
      }
    }
    expect(encodeError(() => encodeData({ ref: "Twice" }, TYPES, 5, "cbor")).message).toContain("loops back to itself");
  });

  it("reads null through an option whose type never reaches one", () => {
    both({ ref: "Nested" }, null);
    both({ option: { ref: "Missing" } }, null);
    expect(encodeError(() => encodeData({ option: { ref: "Missing" } }, TYPES, 1, "cbor")).kind).toBe("unknown_type");
  });

  it("calls another tag on a timestamp or uuid undeclared, through options too", () => {
    for (const [type, input] of [
      ["timestamp", "c0 61 61"],
      ["timestamp", "c5 01"],
      ["uuid", "c1 50 00 11 22 33 44 55 66 77 88 99 aa bb cc dd ee ff"],
      [{ option: "timestamp" }, "c5 01"],
      [{ option: { option: "uuid" } }, "c5 01"],
    ] as const) {
      expect(dataError(() => decodeData(type, TYPES, hexToBytes(input), "cbor")).reason, input).toBe("undeclared_tag");
    }
    expect(dataError(() => decodeData("timestamp", TYPES, hexToBytes("01"), "cbor")).reason).toBe("wrong_type");
    expect(dataError(() => decodeData("uuid", TYPES, hexToBytes("d8 25 01"), "cbor")).reason).toBe("wrong_type");
  });

  it("decodes tagged types inside an option", () => {
    const extra = { kind: "tag", tag: 5n, item: { kind: "uint", value: 1n } };
    const event = { at: new Date(1000), id: UUID, extra };
    const encoded = encodeData({ ref: "Event" }, TYPES, event, "cbor");
    expect(decodeData({ ref: "Event" }, TYPES, encoded, "cbor")).toEqual(event);
    both({ ref: "Event" }, { at: null, id: null, extra: null });
    expect(decodeData({ option: "timestamp" }, TYPES, hexToBytes("c1 01"), "cbor")).toEqual(new Date(1000));
    expect(dataError(() => decodeData({ option: "u8" }, TYPES, hexToBytes("c1 01"), "cbor")).reason).toBe(
      "undeclared_tag",
    );
  });

  it("accepts indefinite lengths in data sections", () => {
    const cbor = (type: ContractType, hex: string): unknown => decodeData(type, TYPES, hexToBytes(hex), "cbor");
    expect(cbor({ list: "u8" }, "9f 01 02 ff")).toEqual([1, 2]);
    expect(cbor("string", "7f 61 61 62 62 63 ff")).toBe("abc");
    expect(cbor("bytes", "5f 41 01 42 02 03 ff")).toEqual(Uint8Array.of(1, 2, 3));
    expect(cbor({ map: "u8" }, "bf 61 61 01 ff")).toEqual(new Map([["a", 1]]));
    expect(cbor({ ref: "Point" }, "bf 61 79 f9 3c 00 61 78 f9 3c 00 ff")).toEqual({ x: 1, y: 1 });
    expect(cbor("any", "9f ff")).toEqual({ kind: "array", items: [] });
    const broken = ["9f 01", "7f 41 01 ff", "5f 61 61 ff", "7f 7f ff ff", "7f 61 c3 61 a9 ff", "bf 61 61 ff", "5f"];
    broken.push("5f 5d ff", "7f 7c ff", "5f 5c 00 ff", "7f 7e ff");
    for (const input of broken) {
      expect(dataError(() => cbor("any", input)).reason, input).toBe("malformed");
    }
    expect(protocolError(() => decodeHeader(hexToBytes("a1 01 9f ff"))).reason).toBe("indefinite_length");
  });

  it("refuses a cbor map with a key twice, in any, typed maps and structs, at any depth, in any encoding", () => {
    for (const hex of [
      "a2 61 61 01 61 61 02",
      "81 a2 61 61 01 61 61 02",
      "bf 61 61 01 61 61 02 ff",
      "a2 61 61 01 78 01 61 02",
      "a2 7f 61 61 ff 01 61 61 02",
      "a2 01 01 18 01 02",
      "a2 20 01 38 00 02",
      "a2 42 01 02 01 5f 41 01 41 02 ff 02",
      "a2 81 01 01 9f 01 ff 02",
      "a2 f9 3c 00 01 fa 3f 80 00 00 02",
      "a2 c1 01 01 c1 18 01 02",
      "a2 f6 01 f6 02",
      "a1 61 6b a2 a1 61 61 01 01 a1 61 61 01 02",
    ]) {
      expect(dataError(() => decodeData("any", TYPES, hexToBytes(hex), "cbor")).reason, hex).toBe("duplicate_key");
    }
    for (const hex of [
      "a2 01 01 f9 3c 00 02",
      "a2 61 61 01 41 61 02",
      "a2 60 01 40 02",
      "a2 01 01 21 02",
      "a2 f9 00 00 01 f9 80 00 02",
      "a2 80 01 a0 02",
      "a2 c1 01 01 c2 01 02",
    ]) {
      expect(() => decodeData("any", TYPES, hexToBytes(hex), "cbor"), hex).not.toThrow();
    }
    for (const [type, hex] of [
      [{ map: "u8" }, "a2 61 61 01 78 01 61 02"],
      [{ ref: "Point" }, "bf 61 78 01 61 78 01 ff"],
    ] as const) {
      expect(dataError(() => decodeData(type, TYPES, hexToBytes(hex), "cbor")).reason, hex).toBe("duplicate_key");
    }
  });

  it("finds a key twice in small and large maps wherever it repeats, in a header too", () => {
    const keyOf = (index: number): CborItem => {
      const n = BigInt(index);
      switch (index % 6) {
        case 0:
          return { kind: "text", value: `k${index}` };
        case 1:
          return { kind: "uint", value: n };
        case 2:
          return { kind: "nint", value: n };
        case 3:
          return { kind: "bytes", value: Uint8Array.of(index, 0) };
        case 4:
          return { kind: "array", items: [{ kind: "uint", value: n }] };
        default:
          return { kind: "float", value: index + 0.5 };
      }
    };
    const mapOf = (keys: CborItem[]): CborItem => ({ kind: "map", entries: keys.map((k) => [k, { kind: "null" }]) });
    for (const count of [2, 16, 17, 40]) {
      const keys = Array.from({ length: count }, (_, i) => keyOf(i));
      const distinct = encodeData("any", TYPES, mapOf(keys), "cbor");
      expect(() => decodeData("any", TYPES, distinct, "cbor"), `${count}`).not.toThrow();
      for (const [first, second] of [
        [0, count - 1],
        [count - 1, 0],
        [Math.floor(count / 2), 1],
      ] as const) {
        if (first === second) continue;
        const repeated = [...keys];
        repeated[second] = keys[first] as CborItem;
        const label = `${count}: ${first} at ${second}`;
        expect(encodeError(() => encodeData("any", TYPES, mapOf(repeated), "cbor")).kind, label).toBe("duplicate_key");
        const parts = repeated.map((k) => hex(encodeData("any", TYPES, k, "cbor")) + " f6");
        const head = count < 24 ? (0xa0 + count).toString(16) : `b8 ${count.toString(16).padStart(2, "0")}`;
        const bytes = hexToBytes(`${head} ${parts.join(" ")}`);
        expect(dataError(() => decodeData("any", TYPES, bytes, "cbor")).reason, label).toBe("duplicate_key");
      }
    }
    const letters = Array.from({ length: 17 }, (_, i) => `61 ${(0x61 + i).toString(16)} 01`);
    expect(decodeHeader(hexToBytes(`b1 ${letters.join(" ")}`))).toHaveLength(17);
    const header = hexToBytes(`b2 ${letters.join(" ")} 61 61 01`);
    expect(protocolError(() => decodeHeader(header)).reason).toBe("duplicate_key");
  });

  it("encodes each map key that holds maps once, without checking its maps again", () => {
    let next = 0n;
    const nested = (depth: number): CborItem => ({
      kind: "map",
      entries: [0, 1, 2, 3].map((): readonly [CborItem, CborItem] => [
        depth === 1 ? { kind: "uint", value: next++ } : nested(depth - 1),
        { kind: "null" },
      ]),
    });
    const value = nested(5);
    const mapKeys = 4 ** 4 + 4 ** 3 + 4 ** 2 + 4;
    const finish = vi.spyOn(ByteWriter.prototype, "finish");
    try {
      const bytes = encodeData("any", TYPES, value, "cbor");
      expect(finish.mock.calls.length).toBeLessThanOrEqual(mapKeys + 1);
      finish.mockClear();
      expect(decodeData("any", TYPES, bytes, "cbor")).toEqual(value);
      expect(finish.mock.calls.length).toBeLessThanOrEqual(mapKeys);
    } finally {
      finish.mockRestore();
    }
  });

  it("refuses to write a cbor map with two keys of one encoding", () => {
    const twice = (key: CborItem): CborItem => ({
      kind: "map",
      entries: [
        [key, { kind: "uint", value: 1n }],
        [key, { kind: "uint", value: 2n }],
      ],
    });
    const keys: CborItem[] = [
      { kind: "text", value: "a" },
      { kind: "uint", value: 1n },
      { kind: "nint", value: 0n },
      { kind: "bytes", value: Uint8Array.of(1) },
      { kind: "array", items: [{ kind: "uint", value: 1n }] },
      { kind: "float", value: 1.5 },
      { kind: "null" },
    ];
    const values: CborItem[] = keys.map(twice);
    values.push({ kind: "array", items: [twice({ kind: "tag", tag: 1n, item: { kind: "uint", value: 0n } })] });
    values.push({ kind: "map", entries: [[twice({ kind: "text", value: "a" }), { kind: "null" }]] });
    values.push(twice({ kind: "array", items: [{ kind: "bytes", value: Uint8Array.of(1) }] }));
    for (const value of values) {
      const label = JSON.stringify(value, (_, v) => (typeof v === "bigint" ? `${v}n` : v));
      expect(encodeError(() => encodeData("any", TYPES, value, "cbor")).kind, label).toBe("duplicate_key");
    }
    const distinct: CborItem = {
      kind: "map",
      entries: [
        [{ kind: "uint", value: 1n }, { kind: "null" }],
        [{ kind: "float", value: 1 }, { kind: "null" }],
        [{ kind: "float", value: 0 }, { kind: "null" }],
        [{ kind: "float", value: -0 }, { kind: "null" }],
        [{ kind: "text", value: "a" }, { kind: "null" }],
        [{ kind: "bytes", value: TEXT.encode("a") }, { kind: "null" }],
      ],
    };
    expect(hex(encodeData("any", TYPES, distinct, "cbor"))).toBe(
      "a6 01 f6 f9 3c 00 f6 f9 00 00 f6 f9 80 00 f6 61 61 f6 41 61 f6",
    );
  });

  it("reads JSON -0 as a float", () => {
    expect(dataError(() => decodeData("u8", TYPES, json("-0"), "json")).reason).toBe("wrong_type");
    expect(decodeData("any", TYPES, json("-0"), "json")).toEqual({ kind: "float", value: -0 });
    expect(decodeData("any", TYPES, json("0"), "json")).toEqual({ kind: "uint", value: 0n });
  });

  it("refuses an any that is not an item and a unit variant with a value", () => {
    for (const codec of ["cbor", "json"] as const) {
      const a = { kind: "text", value: "a" };
      for (const value of [
        5,
        undefined,
        null,
        { kind: "array", items: [undefined] },
        { kind: "map", entries: [[a, undefined]] },
        { kind: "map", entries: [[undefined, a]] },
      ]) {
        expect(encodeError(() => encodeData("any", TYPES, value, codec)).kind).toBe("invalid_value");
      }
      const unit = encodeError(() => encodeData({ ref: "Closed" }, TYPES, { kind: "A", value: 3 }, codec));
      expect(unit.kind).toBe("invalid_value");
    }
    expect(encodeError(() => encodeData("any", TYPES, { kind: "nope" }, "cbor")).kind).toBe("invalid_value");
    expect(encodeError(() => encodeData("any", TYPES, undefined, "cbor")).kind).toBe("invalid_value");
  });

  it("copies decoded any bytes out of the input", () => {
    const input = hexToBytes("42 01 02");
    const item = decodeData("any", TYPES, input, "cbor") as { value: Uint8Array };
    input[1] = 9;
    expect([...item.value]).toEqual([1, 2]);
  });
});

const NAMED: Types = {
  Local: {
    struct: {
      fields: [
        { name: "id", type: "u8" },
        { name: "sent_at", local: "sentAt", type: "timestamp" },
        { name: "reply_to", local: "replyTo", type: { option: "u8" }, optional: true },
      ],
    },
  },
  Plain: { struct: { fields: [{ name: "id", type: "u8" }, { name: "sent_at", type: "timestamp" }] } },
  Wide: {
    struct: {
      fields: [
        { name: "id", type: "u8" },
        { name: "sent_at", type: "timestamp" },
        { name: "__proto__", type: "u8" },
        { name: "constructor", type: "u8" },
        { name: "toString", type: "u8" },
      ],
    },
  },
};

describe("struct fields with a local name", () => {
  it("reads and writes each field by its local name and puts the manifest name on the wire", () => {
    const value = { id: 1, sentAt: new Date(1000), replyTo: 2 };
    expect(textOf(encodeData({ ref: "Local" }, NAMED, value, "json"))).toBe(
      '{"id":1,"sent_at":"1970-01-01T00:00:01.000Z","reply_to":2}',
    );
    expect(hex(encodeData({ ref: "Local" }, NAMED, value, "cbor"))).toBe(
      "a3 62 69 64 01 67 73 65 6e 74 5f 61 74 c1 01 68 72 65 70 6c 79 5f 74 6f 02",
    );
    for (const codec of ["cbor", "json"] as const) {
      const decoded = decodeData({ ref: "Local" }, NAMED, encodeData({ ref: "Local" }, NAMED, value, codec), codec);
      expect(decoded, codec).toEqual(value);
      expect(Object.keys(decoded as object), codec).toEqual(["id", "sentAt", "replyTo"]);
    }
    const wire = encodeData({ ref: "Plain" }, NAMED, { id: 1, sent_at: new Date(1000) }, "json");
    expect(decodeData({ ref: "Local" }, NAMED, wire, "json")).toEqual({ id: 1, sentAt: new Date(1000), replyTo: null });
  });

  it("names a field by its local name in an encode error and by its wire name in a decode error", () => {
    for (const codec of ["cbor", "json"] as const) {
      const missing = encodeError(() => encodeData({ ref: "Local" }, NAMED, { id: 1, sent_at: new Date(1000) }, codec));
      expect([missing.kind, missing.message, missing.path], codec).toEqual([
        "missing_field",
        "missing field sentAt at $.sentAt",
        "$.sentAt",
      ]);
      const wrong = encodeError(() => encodeData({ ref: "Local" }, NAMED, { id: 1, sentAt: "now" }, codec));
      expect([wrong.kind, wrong.path], codec).toEqual(["invalid_value", "$.sentAt"]);
      const nested = encodeError(() =>
        encodeData({ list: { ref: "Local" } }, NAMED, [{ id: 1, sentAt: new Date(1000), replyTo: 300 }], codec),
      );
      expect([nested.kind, nested.path], codec).toEqual(["out_of_range", "$[0].replyTo"]);
    }
    const absent = dataError(() => decodeData({ ref: "Local" }, NAMED, json('{"id":1}'), "json"));
    expect([absent.reason, absent.path]).toEqual(["missing_field", "$.sent_at"]);
    const untagged = hexToBytes("a2 62 69 64 01 67 73 65 6e 74 5f 61 74 01");
    const bad = dataError(() => decodeData({ ref: "Local" }, NAMED, untagged, "cbor"));
    expect([bad.reason, bad.path]).toEqual(["wrong_type", "$.sent_at"]);
  });

  it("drops wire keys named like Object.prototype members, with and without local names", () => {
    const extra = Object.fromEntries([
      ["id", 1],
      ["sent_at", new Date(1000)],
      ["__proto__", 2],
      ["constructor", 3],
      ["toString", 4],
    ]);
    for (const codec of ["cbor", "json"] as const) {
      const bytes = encodeData({ ref: "Wide" }, NAMED, extra, codec);
      for (const [ref, keys] of [
        ["Local", ["id", "sentAt", "replyTo"]],
        ["Plain", ["id", "sent_at"]],
      ] as const) {
        const value = decodeData({ ref }, NAMED, bytes, codec) as Record<string, unknown>;
        expect(Object.getPrototypeOf(value), `${ref} ${codec}`).toBe(Object.prototype);
        expect(Object.keys(value), `${ref} ${codec}`).toEqual(keys);
        for (const name of ["__proto__", "constructor", "toString"]) {
          expect(Object.hasOwn(value, name), `${ref} ${codec} ${name}`).toBe(false);
        }
        expect(value.toString, `${ref} ${codec}`).toBe(Object.prototype.toString);
      }
    }
  });
});
