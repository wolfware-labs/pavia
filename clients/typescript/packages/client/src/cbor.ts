import { ByteWriter, compareBytes, isByte } from "./bytes.js";
import { EncodeError, type HeaderErrorReason, ProtocolError } from "./errors.js";
import { isBytes } from "./realm.js";
import { textOfUtf8, utf8Of } from "./utf8.js";

/**
 * One CBOR item of a header section (spec 5.4.1) or a data section (spec 12.3). Integers are
 * `bigint` so every 64-bit value is exact; `nint` holds `n` for the integer `-1 - n`, as CBOR major
 * type 1 does. A `tag` only occurs in data sections; headers refuse tags.
 */
export type CborItem =
  | { readonly kind: "uint"; readonly value: bigint }
  | { readonly kind: "nint"; readonly value: bigint }
  | { readonly kind: "bytes"; readonly value: Uint8Array }
  | { readonly kind: "text"; readonly value: string }
  | { readonly kind: "array"; readonly items: readonly CborItem[] }
  | { readonly kind: "map"; readonly entries: CborMap }
  | { readonly kind: "bool"; readonly value: boolean }
  | { readonly kind: "null" }
  | { readonly kind: "undefined" }
  | { readonly kind: "simple"; readonly value: number }
  | { readonly kind: "float"; readonly value: number }
  | { readonly kind: "tag"; readonly tag: bigint; readonly item: CborItem };

/** The entries of a CBOR map, in the order they were decoded or given. */
export type CborMap = readonly (readonly [CborItem, CborItem])[];

/**
 * Whether `value` has the fields its `kind` needs as a {@link CborItem}: a `bigint` for `uint` and
 * `nint`, a `Uint8Array`, a string, a boolean or a number for the scalar kinds, an `items` array, an
 * `entries` array of pairs, a `bigint` tag with an item. Children are not checked.
 */
export function hasCborItemShape(value: unknown): value is CborItem {
  if (typeof value !== "object" || value === null) return false;
  const item = value as Readonly<Record<string, unknown>>;
  const field = item["value"];
  switch (item["kind"]) {
    case "uint":
    case "nint":
      return typeof field === "bigint";
    case "bytes":
      return isBytes(field);
    case "text":
      return typeof field === "string";
    case "bool":
      return typeof field === "boolean";
    case "simple":
    case "float":
      return typeof field === "number";
    case "null":
    case "undefined":
      return true;
    case "array":
      return Array.isArray(item["items"]);
    case "map": {
      const entries = item["entries"];
      return Array.isArray(entries) && entries.every((entry) => Array.isArray(entry) && entry.length === 2);
    }
    case "tag":
      return typeof item["tag"] === "bigint" && item["item"] !== undefined;
    default:
      return false;
  }
}

/** The limits a receiver applies to a header section (spec 5.4.1, 16). */
export interface HeaderLimits {
  /** The largest header in bytes, inclusive. Default 16384. */
  readonly maxSize: number;
  /**
   * The deepest nesting of arrays and maps; the header map itself has depth 1. Default 16. A value
   * above 127 counts as 127, the deepest the decoder reads, so no limit lets input overflow the
   * stack.
   */
  readonly maxDepth: number;
}

/**
 * The deepest nesting, and the most tags on a path, that the codecs take whatever a limit asks for,
 * as `pavia-proto` caps them.
 */
export const DEPTH_CEILING = 127;

/**
 * `maxDepth` capped at {@link DEPTH_CEILING}, the depth the codecs apply.
 *
 * @throws RangeError when `maxDepth` is not a non-negative integer.
 */
export function depthLimit(maxDepth: number): number {
  checkLimit("maxDepth", maxDepth);
  return Math.min(maxDepth, DEPTH_CEILING);
}

/** The defaults of spec 5.4.1: 16 KiB and depth 16. */
export const DEFAULT_HEADER_LIMITS: HeaderLimits = { maxSize: 16_384, maxDepth: 16 };

const UNSIGNED = 0;
const NEGATIVE = 1;
/** CBOR major type 2, byte strings. */
export const BYTES = 2;
const TEXT = 3;
/** CBOR major type 4, arrays. */
export const ARRAY = 4;
/** CBOR major type 5, maps. */
export const MAP = 5;
/** CBOR major type 6, tags. */
export const TAG = 6;
const SIMPLE = 7;
/** The largest CBOR integer argument, 2^64 - 1. */
export const MAX_U64 = (1n << 64n) - 1n;
const ARGUMENT_WIDTH: Readonly<Record<number, number>> = { 24: 1, 25: 2, 26: 4, 27: 8 };
const WIDTH_INFO: Readonly<Record<number, number>> = { 1: 24, 2: 25, 4: 26, 8: 27 };

/**
 * Encodes `header` as a CBOR map in core deterministic encoding (RFC 8949 section 4.2.1):
 * definite lengths, shortest integer and float forms, and the keys of every map sorted by their
 * encoded bytes. An empty map encodes as `a0`; a frame without a header writes no bytes instead.
 *
 * @throws {@link EncodeError} `duplicate_key` when two keys of one map encode the same,
 * `reserved_simple_value` for a simple value from 20 to 31, `out_of_range` for an integer
 * outside 0 to 2^64 - 1, `tag_in_header` for a tag, and `invalid_value` for an item whose `kind`
 * is not a {@link CborItem} kind.
 */
export function encodeHeader(header: CborMap): Uint8Array {
  const out = new ByteWriter();
  writeMap(out, header);
  return out.finish();
}

/**
 * Encodes one item deterministically, as {@link encodeHeader} does for map entries.
 *
 * @throws {@link EncodeError} for the same reasons as {@link encodeHeader}.
 */
export function encodeCborItem(value: CborItem): Uint8Array {
  const out = new ByteWriter();
  writeValue(out, value, "header");
  return out.finish();
}

/**
 * Appends `value` as a data section item (spec 12.3): tags are written, and map entries keep the
 * order they have, since the typed layer has put them in theirs. Integers, lengths and floats
 * take their shortest form.
 *
 * @throws {@link EncodeError} `duplicate_key` for a map with two keys that encode the same,
 * and `reserved_simple_value`, `out_of_range`, `lone_surrogate` or `invalid_value`, as
 * {@link encodeHeader}.
 */
export function writeCborItem(out: ByteWriter, value: CborItem): void {
  writeValue(out, value, "data");
}

const SCRATCH = new DataView(new ArrayBuffer(8));

function checkItem(value: unknown): void {
  if (!hasCborItemShape(value)) {
    throw new EncodeError("invalid_value", "not a CBOR item: a field is missing or of the wrong type");
  }
}

/**
 * How {@link writeValue} writes an item: `header` sorts map keys and refuses tags, `data` keeps
 * the order held and refuses a map with a key twice, and `key` writes a data-section map key as
 * `data` does to compare it with the others, without checking its maps again: they were checked
 * where the key was read or written, and checking them in every comparison made a chain of maps
 * nested as keys cost time quadratic in its size.
 */
type Form = "header" | "data" | "key";

function writeValue(out: ByteWriter, value: CborItem, form: Form): void {
  checkItem(value);
  switch (value.kind) {
    case "uint":
      return writeHead(out, UNSIGNED, value.value);
    case "nint":
      return writeHead(out, NEGATIVE, value.value);
    case "bytes":
      writeHead(out, BYTES, BigInt(value.value.length));
      return out.bytes(value.value);
    case "text":
      return writeText(out, value.value);
    case "array":
      writeHead(out, ARRAY, BigInt(value.items.length));
      for (const item of value.items) writeValue(out, item, form);
      return;
    case "map": {
      if (form === "header") return writeMap(out, value.entries);
      writeHead(out, MAP, BigInt(value.entries.length));
      for (const [key, item] of value.entries) {
        writeValue(out, key, form);
        writeValue(out, item, form);
      }
      if (form === "data" && repeatsDataKey(value.entries)) {
        throw new EncodeError("duplicate_key", "a cbor map holds the same key twice");
      }
      return;
    }
    case "tag":
      if (form === "header") throw new EncodeError("tag_in_header", `tag ${value.tag} in a header`);
      writeHead(out, TAG, value.tag);
      return writeValue(out, value.item, form);
    case "bool":
      return out.byte(value.value ? 0xf5 : 0xf4);
    case "null":
      return out.byte(0xf6);
    case "undefined":
      return out.byte(0xf7);
    case "simple":
      if (!isByte(value.value)) {
        throw new EncodeError("out_of_range", `simple value ${value.value} is outside 0 to 255`);
      }
      if (value.value >= 20 && value.value < 32) {
        throw new EncodeError(
          "reserved_simple_value",
          `simple value ${value.value} has no CBOR form: 20 to 23 are false, true, null and undefined, ` +
            "24 to 31 are reserved",
        );
      }
      return writeHead(out, SIMPLE, BigInt(value.value));
    case "float":
      return writeFloat(out, value.value);
  }
}

/**
 * Appends `text` as a CBOR text string.
 *
 * @throws {@link EncodeError} `lone_surrogate` for text with no UTF-8 form.
 */
export function writeText(out: ByteWriter, text: string): void {
  writeUtf8(out, utf8Of(text));
}

/** Appends already encoded UTF-8 bytes as a CBOR text string. */
export function writeUtf8(out: ByteWriter, utf8: Uint8Array): void {
  writeHead(out, TEXT, BigInt(utf8.length));
  out.bytes(utf8);
}

function writeMap(out: ByteWriter, entries: CborMap): void {
  if (!Array.isArray(entries)) {
    throw new EncodeError("invalid_value", "a CBOR map takes an array of entries");
  }
  for (const entry of entries as readonly unknown[]) {
    if (!Array.isArray(entry) || entry.length !== 2) {
      throw new EncodeError("invalid_value", "a CBOR map entry is a pair");
    }
    checkItem(entry[0]);
  }
  if (entries.every(([key]) => key.kind === "uint")) return writeUintKeyedMap(out, entries);
  const encoded = entries.map(([key, value]) => ({ key: encodeCborItem(key), value }));
  encoded.sort((a, b) => compareBytes(a.key, b.key));
  for (let i = 1; i < encoded.length; i++) {
    if (compareBytes((encoded[i - 1] as { key: Uint8Array }).key, (encoded[i] as { key: Uint8Array }).key) === 0) {
      throw new EncodeError("duplicate_key", "header map has a duplicate key");
    }
  }
  writeHead(out, MAP, BigInt(encoded.length));
  for (const { key, value } of encoded) {
    out.bytes(key);
    writeValue(out, value, "header");
  }
}

function writeUintKeyedMap(out: ByteWriter, entries: CborMap): void {
  const sorted = [...entries].sort(([a], [b]) => {
    const x = (a as { value: bigint }).value;
    const y = (b as { value: bigint }).value;
    return x < y ? -1 : x > y ? 1 : 0;
  });
  writeHead(out, MAP, BigInt(sorted.length));
  let previous: bigint | undefined;
  for (const [key, value] of sorted) {
    const n = (key as { value: bigint }).value;
    if (n === previous) throw new EncodeError("duplicate_key", "header map has a duplicate key");
    previous = n;
    writeHead(out, UNSIGNED, n);
    writeValue(out, value, "header");
  }
}

/**
 * Refuses a CBOR head argument outside 0 to 2^64 - 1, the integers a `uint` or `nint` item holds.
 *
 * @throws {@link EncodeError} `out_of_range`.
 */
export function checkArgument(argument: bigint): void {
  if (argument < 0n || argument > MAX_U64) {
    throw new EncodeError("out_of_range", `CBOR argument ${argument} is outside 0 to 2^64 - 1`);
  }
}

/**
 * Appends a CBOR head in its shortest form.
 *
 * @throws {@link EncodeError} `out_of_range` for an argument outside 0 to 2^64 - 1.
 */
export function writeHead(out: ByteWriter, major: number, argument: bigint): void {
  checkArgument(argument);
  const type = major * 32;
  if (argument < 24n) return out.byte(type + Number(argument));
  const width = argument < 0x100n ? 1 : argument < 0x1_0000n ? 2 : argument < 0x1_0000_0000n ? 4 : 8;
  out.byte(type + (WIDTH_INFO[width] as number));
  for (let i = width - 1; i >= 0; i--) out.byte(Number((argument >> BigInt(8 * i)) & 0xffn));
}

/** Appends `x` as the narrowest CBOR float that holds it exactly, NaN as `f9 7e 00`. */
export function writeFloat(out: ByteWriter, x: number): void {
  const half = Number.isNaN(x) ? 0x7e00 : halfBits(x);
  if (half !== undefined) {
    out.byte(0xf9);
    out.byte(half >>> 8);
    out.byte(half & 0xff);
  } else if (hasF32Form(x)) {
    out.byte(0xfa);
    SCRATCH.setFloat32(0, x);
    writeScratch(out, 4);
  } else {
    out.byte(0xfb);
    SCRATCH.setFloat64(0, x);
    writeScratch(out, 8);
  }
}

function writeScratch(out: ByteWriter, length: number): void {
  for (let i = 0; i < length; i++) out.byte(SCRATCH.getUint8(i));
}

function halfBits(x: number): number | undefined {
  if (!hasF32Form(x)) return undefined;
  SCRATCH.setFloat32(0, x);
  const bits = SCRATCH.getUint32(0);
  const sign = bits >>> 31 ? 0x8000 : 0;
  const exponent = (bits >>> 23) & 0xff;
  const mantissa = bits & 0x7f_ffff;
  if (exponent === 0xff) return sign | 0x7c00;
  if (exponent === 0) return mantissa === 0 ? sign : undefined;
  const e = exponent - 127;
  if (e > 15 || e < -24) return undefined;
  if (e >= -14) return mantissa & 0x1fff ? undefined : sign | ((e + 15) << 10) | (mantissa >>> 13);
  const significand = 0x80_0000 + mantissa;
  const divisor = 2 ** -(e + 1);
  return significand % divisor === 0 ? sign | (significand / divisor) : undefined;
}

/** Whether `x` has an exact single-precision form; NaN has one. */
export function hasF32Form(x: number): boolean {
  return Math.fround(x) === x || Number.isNaN(x);
}

/** `x` rounded to the nearest IEEE 754 half-precision value, ties to even, as `f16::from_f64` does. */
export function toHalf(x: number): number {
  if (!Number.isFinite(x) || x === 0) return x;
  const a = Math.abs(x);
  if (a >= 65_520) return Math.sign(x) * Infinity;
  SCRATCH.setFloat64(0, a);
  const exponent = ((SCRATCH.getUint16(0) >> 4) & 0x7ff) - 1023;
  const ulp = 2 ** (Math.max(exponent, -14) - 10);
  const q = a / ulp;
  const floor = Math.floor(q);
  const rest = q - floor;
  const rounded = rest > 0.5 || (rest === 0.5 && floor % 2 === 1) ? floor + 1 : floor;
  return Math.sign(x) * rounded * ulp;
}

/**
 * Decodes a header section as a receiver does (spec 5.4.1). An empty section is no header and
 * returns `undefined`. Unknown keys are kept; the typed frame layer ignores them.
 *
 * @throws {@link ProtocolError} `malformed_header`, with the rule that failed as its `reason`.
 * @throws RangeError when `limits.maxSize` or `limits.maxDepth` is not a non-negative integer.
 */
export function decodeHeader(bytes: Uint8Array, limits: HeaderLimits = DEFAULT_HEADER_LIMITS): CborMap | undefined {
  checkLimit("maxSize", limits.maxSize);
  const maxDepth = depthLimit(limits.maxDepth);
  if (bytes.length === 0) return undefined;
  if (bytes.length > limits.maxSize) throw refuse("too_large");
  const first = bytes[0] as number;
  if (first === 0xbf) throw refuse("indefinite_length");
  if (first >= 0x38 && first <= 0x3b && bytes.length < 2) throw refuse("malformed");
  if (first < 0xa0 || first > 0xbb) throw refuse("not_a_map");
  const reader = new Reader(bytes, maxDepth, false, refuse);
  const map = reader.map(reader.deeper(0));
  if (reader.pos < bytes.length) throw refuse("trailing_bytes");
  return map;
}

/**
 * Decodes one CBOR item that fills `bytes`, as a data section (spec 12.3) is read before its type
 * is applied: tags are allowed and add no depth, indefinite lengths are read, a map with two keys
 * of one value or encoding is refused at any depth, and byte strings are copied out of `bytes`.
 * A top-level array or map has depth 1, and the path from the root to any item holds at most
 * `maxDepth` tags, in one run or spread between arrays and maps, as `pavia-proto` reads them.
 * A `maxDepth` above {@link DEPTH_CEILING} counts as the ceiling.
 *
 * @throws the error `fail` returns for the first rule that fails, with the same reasons as
 * {@link decodeHeader} but `not_a_map`, `too_large`, `tag` and `indefinite_length`.
 * @throws RangeError when `maxDepth` is not a non-negative integer.
 */
export function decodeCborItem(
  bytes: Uint8Array,
  maxDepth: number,
  fail: (reason: HeaderErrorReason) => Error,
): CborItem {
  const reader = new Reader(bytes, depthLimit(maxDepth), true, fail);
  const item = reader.value(0);
  if (reader.pos < bytes.length) throw fail("trailing_bytes");
  return item;
}

/**
 * Refuses a limit that is not a non-negative integer: with NaN or Infinity every comparison against
 * it is false, so nothing would be bounded.
 *
 * @throws RangeError.
 */
export function checkLimit(name: string, value: number): void {
  if (!Number.isSafeInteger(value) || value < 0) throw new RangeError(`${name} ${value} is not a non-negative integer`);
}

function refuse(reason: HeaderErrorReason): ProtocolError {
  return new ProtocolError("malformed_header", { reason });
}

class Reader {
  pos = 0;

  constructor(
    private readonly bytes: Uint8Array,
    private readonly maxDepth: number,
    private readonly data: boolean,
    private readonly fail: (reason: HeaderErrorReason) => Error,
  ) {}

  deeper(depth: number): number {
    if (depth + 1 > this.maxDepth) throw this.fail("too_deep");
    return depth + 1;
  }

  /**
   * Reads a map of definite length, refusing a key twice: in a header a key that is not an
   * integer, text or a byte string compares by the bytes received, in a data section as
   * {@link repeatsDataKey} compares it.
   */
  map(depth: number, tags = 0): CborMap {
    const length = this.head();
    const entries: (readonly [CborItem, CborItem])[] = [];
    if (this.data) {
      for (let i = 0n; i < length; i++) entries.push([this.value(depth, tags), this.value(depth, tags)]);
      if (repeatsDataKey(entries)) throw this.fail("duplicate_key");
      return entries;
    }
    const seen = new KeySet();
    for (let i = 0n; i < length; i++) {
      const start = this.pos;
      const key = this.value(depth, tags);
      if (!seen.addReceived(key, this.bytes, start, this.pos)) throw this.fail("duplicate_key");
      entries.push([key, this.value(depth, tags)]);
    }
    return entries;
  }

  private indefinite(major: number, depth: number, tags: number): CborItem {
    this.pos++;
    switch (major) {
      case BYTES: {
        const out = new ByteWriter();
        while (!this.atBreak()) out.bytes(this.chunk(BYTES));
        return { kind: "bytes", value: out.finish() };
      }
      case TEXT: {
        let text = "";
        while (!this.atBreak()) {
          const part = textOfUtf8(this.chunk(TEXT));
          if (part === undefined) throw this.fail("malformed");
          text += part;
        }
        return { kind: "text", value: text };
      }
      case ARRAY: {
        const inner = this.deeper(depth);
        const items: CborItem[] = [];
        while (!this.atBreak()) items.push(this.value(inner, tags));
        return { kind: "array", items };
      }
      default: {
        const inner = this.deeper(depth);
        const entries: (readonly [CborItem, CborItem])[] = [];
        while (!this.atBreak()) entries.push([this.value(inner, tags), this.value(inner, tags)]);
        if (repeatsDataKey(entries)) throw this.fail("duplicate_key");
        return { kind: "map", entries };
      }
    }
  }

  private chunk(major: number): Uint8Array {
    const head = this.bytes[this.pos] as number;
    if (head >> 5 !== major || (head & 0x1f) >= 28) throw this.fail("malformed");
    return this.take(this.head());
  }

  private atBreak(): boolean {
    const next = this.bytes[this.pos];
    if (next === undefined) throw this.fail("malformed");
    if (next !== 0xff) return false;
    this.pos++;
    return true;
  }

  /**
   * The item at the reader's position, inside `depth` arrays and maps and `tags` tags counted from
   * the root. Each is at most `maxDepth`, so tags spread along a path cannot recurse past twice
   * the limit.
   */
  value(depth: number, tags = 0): CborItem {
    const first = this.bytes[this.pos];
    if (first === undefined) throw this.fail("malformed");
    const major = first >> 5;
    const info = first & 0x1f;
    if (info === 31 && major >= BYTES && major <= MAP) {
      if (!this.data) throw this.fail("indefinite_length");
      return this.indefinite(major, depth, tags);
    }
    if (info >= 28) throw this.fail("malformed");
    if (major === TAG) {
      if (!this.data) throw this.fail("tag");
      if (tags === this.maxDepth) throw this.fail("too_deep");
      const tag = this.head();
      return { kind: "tag", tag, item: this.value(depth, tags + 1) };
    }
    switch (major) {
      case UNSIGNED:
        return { kind: "uint", value: this.head() };
      case NEGATIVE:
        return { kind: "nint", value: this.head() };
      case BYTES: {
        const value = this.take(this.head());
        return { kind: "bytes", value: this.data ? value.slice() : value };
      }
      case TEXT: {
        const value = textOfUtf8(this.take(this.head()));
        if (value === undefined) throw this.fail("malformed");
        return { kind: "text", value };
      }
      case ARRAY: {
        const inner = this.deeper(depth);
        const length = this.head();
        const items: CborItem[] = [];
        for (let i = 0n; i < length; i++) items.push(this.value(inner, tags));
        return { kind: "array", items };
      }
      case MAP:
        return { kind: "map", entries: this.map(this.deeper(depth), tags) };
      default:
        return this.simple(info);
    }
  }

  private simple(info: number): CborItem {
    if (info < 20) {
      this.pos++;
      return { kind: "simple", value: info };
    }
    switch (info) {
      case 20:
      case 21:
        this.pos++;
        return { kind: "bool", value: info === 21 };
      case 22:
        this.pos++;
        return { kind: "null" };
      case 23:
        this.pos++;
        return { kind: "undefined" };
      case 24: {
        const value = this.bytes[this.pos + 1];
        if (value === undefined || value < 32) throw this.fail("malformed");
        this.pos += 2;
        return { kind: "simple", value };
      }
      default: {
        const width = ARGUMENT_WIDTH[info] as number;
        const raw = this.take(BigInt(width), 1);
        const view = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
        const value = width === 2 ? fromHalf(view.getUint16(0)) : width === 4 ? view.getFloat32(0) : view.getFloat64(0);
        return { kind: "float", value };
      }
    }
  }

  private head(): bigint {
    const info = (this.bytes[this.pos] as number) & 0x1f;
    this.pos++;
    if (info < 24) return BigInt(info);
    const width = ARGUMENT_WIDTH[info] as number;
    if (this.bytes.length - this.pos < width) throw this.fail("malformed");
    let n = 0n;
    for (let i = 0; i < width; i++) n = n * 256n + BigInt(this.bytes[this.pos + i] as number);
    this.pos += width;
    return n;
  }

  private take(length: bigint, skip = 0): Uint8Array {
    this.pos += skip;
    if (length > BigInt(this.bytes.length - this.pos)) throw this.fail("malformed");
    const end = this.pos + Number(length);
    const out = this.bytes.subarray(this.pos, end);
    this.pos = end;
    return out;
  }
}

/**
 * The most keys {@link repeatsDataKey} and a {@link KeySet} compare one by one, 120 comparisons at
 * most, before a map's keys go into sets. A set per map made `data/decode/cbor_map_any` about 2.7
 * times as slow as with no check.
 */
const PAIRWISE_KEYS = 16;

/**
 * Whether two keys of a data-section map are one key: integers, text and byte strings by value,
 * any other key by the bytes the encoder writes for it, so two encodings of one item are one key
 * whichever the decoder received. A map of up to {@link PAIRWISE_KEYS} entries compares each pair
 * in place, with no allocation, until two keys compare by their bytes; that map, and any larger
 * one, goes through a {@link KeySet}, which encodes each key once.
 */
function repeatsDataKey(entries: CborMap): boolean {
  if (entries.length > PAIRWISE_KEYS) return repeatsEncodedKey(entries);
  for (let i = 1; i < entries.length; i++) {
    const key = (entries[i] as readonly [CborItem, CborItem])[0];
    for (let j = 0; j < i; j++) {
      const same = sameValueKey((entries[j] as readonly [CborItem, CborItem])[0], key);
      if (same === undefined) return repeatsEncodedKey(entries);
      if (same) return true;
    }
  }
  return false;
}

function repeatsEncodedKey(entries: CborMap): boolean {
  const seen = new KeySet();
  return !entries.every(([key]) => seen.addEncoded(key));
}

/**
 * Whether two keys are one key when either is an integer, text or a byte string, compared by
 * value; `undefined` when both compare by their bytes.
 */
function sameValueKey(a: CborItem, b: CborItem): boolean | undefined {
  if (a.kind === "uint" || a.kind === "nint" || a.kind === "text") return b.kind === a.kind && b.value === a.value;
  if (a.kind === "bytes") return b.kind === "bytes" && compareBytes(a.value, b.value) === 0;
  return groupOf(b) === RAW_KEY ? undefined : false;
}

const UINT_KEY = 0;
const NINT_KEY = 1;
const TEXT_KEY = 2;
const BYTES_KEY = 3;
const RAW_KEY = 4;

/**
 * The keys of one map, to find one twice: integers, text and byte strings by value, whatever width
 * or chunks encode them, and any other key by bytes the caller picks. Each key is a group and an id
 * in that group; the first {@link PAIRWISE_KEYS} are compared one by one, the rest through a set per
 * group.
 */
class KeySet {
  private readonly groups: number[] = [];
  private readonly ids: (bigint | string)[] = [];
  private sets: (Set<bigint | string> | undefined)[] | undefined;

  /** Adds `key`, read from `bytes` at `start` to `end`; false when the map already holds it. */
  addReceived(key: CborItem, bytes: Uint8Array, start: number, end: number): boolean {
    return this.add(groupOf(key), idOf(key) ?? byteString(bytes.subarray(start, end)));
  }

  /** Adds `key`, comparing it by the bytes a data section writes for it; false when the map already holds it. */
  addEncoded(key: CborItem): boolean {
    return this.add(groupOf(key), idOf(key) ?? byteString(encodedDataItem(key)));
  }

  private add(group: number, id: bigint | string): boolean {
    if (this.sets === undefined) {
      for (let i = 0; i < this.ids.length; i++) {
        if (this.groups[i] === group && this.ids[i] === id) return false;
      }
      if (this.ids.length < PAIRWISE_KEYS) {
        this.groups.push(group);
        this.ids.push(id);
        return true;
      }
      this.sets = [];
      for (let i = 0; i < this.ids.length; i++) {
        this.setOf(this.groups[i] as number).add(this.ids[i] as bigint | string);
      }
    }
    const set = this.setOf(group);
    if (set.has(id)) return false;
    set.add(id);
    return true;
  }

  private setOf(group: number): Set<bigint | string> {
    const sets = this.sets as (Set<bigint | string> | undefined)[];
    return (sets[group] ??= new Set());
  }
}

function groupOf(key: CborItem): number {
  switch (key.kind) {
    case "uint":
      return UINT_KEY;
    case "nint":
      return NINT_KEY;
    case "text":
      return TEXT_KEY;
    case "bytes":
      return BYTES_KEY;
    default:
      return RAW_KEY;
  }
}

/** The id of an integer, text or byte-string key in its group; other keys compare by their bytes. */
function idOf(key: CborItem): bigint | string | undefined {
  switch (key.kind) {
    case "uint":
    case "nint":
    case "text":
      return key.value;
    case "bytes":
      return byteString(key.value);
    default:
      return undefined;
  }
}

/** `bytes` as a string of one UTF-16 code unit per byte, a key two byte strings share only when equal. */
function byteString(bytes: Uint8Array): string {
  let out = "";
  for (const b of bytes) out += String.fromCharCode(b);
  return out;
}

function encodedDataItem(value: CborItem): Uint8Array {
  const out = new ByteWriter();
  writeValue(out, value, "key");
  return out.finish();
}

function fromHalf(bits: number): number {
  const sign = bits & 0x8000 ? -1 : 1;
  const exponent = (bits >> 10) & 0x1f;
  const fraction = bits & 0x3ff;
  if (exponent === 0) return sign * fraction * 2 ** -24;
  if (exponent === 0x1f) return fraction === 0 ? sign * Infinity : NaN;
  return sign * (1024 + fraction) * 2 ** (exponent - 25);
}
