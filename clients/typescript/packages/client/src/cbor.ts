import { keyRecords, PAIRWISE_KEYS, VALUE_COST } from "./budget.js";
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
 * The deepest nesting, and the most tags on a path, that the decoders take whatever a limit asks for,
 * as `pavia-proto` caps them.
 */
export const DEPTH_CEILING = 127;

/**
 * `maxDepth` capped at {@link DEPTH_CEILING}, the depth a decoder applies.
 *
 * @throws RangeError when `maxDepth` is not a non-negative integer.
 */
export function depthLimit(maxDepth: number): number {
  checkLimit("maxDepth", maxDepth);
  return Math.min(maxDepth, DEPTH_CEILING);
}

/**
 * The largest header every receiver reads (spec 5.4.1), which a sender checks against. A constant
 * of its own, so that a change to {@link DEFAULT_HEADER_LIMITS} cannot lift the sender's check.
 */
export const PEER_HEADER_SIZE = 16_384;

/** The defaults of spec 5.4.1: 16 KiB and depth 16. */
export const DEFAULT_HEADER_LIMITS: HeaderLimits = { maxSize: PEER_HEADER_SIZE, maxDepth: 16 };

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
 * How {@link writeValue} writes an item: `header` sorts map keys and refuses tags, and `data` keeps
 * the order held and refuses a map with a key twice.
 */
type Form = "header" | "data";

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
    case "map":
      return form === "header" ? writeMap(out, value.entries) : writeDataMap(out, value.entries);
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
 * Appends a data-section map, keeping the order held: integer, text and byte-string keys compared
 * by value, until a key of another kind hands the rest of the map to
 * {@link writeEntriesWithCompositeKeys}. A map of one entry cannot repeat a key and no key reads
 * its key's number, so its key, of any kind, is written without {@link KeyTokens}.
 *
 * @throws {@link EncodeError} `duplicate_key` when two keys of the map are one key.
 */
function writeDataMap(out: ByteWriter, entries: CborMap): void {
  writeHead(out, MAP, BigInt(entries.length));
  for (let i = 0; i < entries.length; i++) {
    const [key, item] = entries[i] as readonly [CborItem, CborItem];
    if (!isPlainKey(key) && entries.length !== 1) return writeEntriesWithCompositeKeys(out, entries, i);
    writeValue(out, key, "data");
    writeValue(out, item, "data");
  }
  if (repeatsPlainKey(entries)) throw repeatedKey();
}

function repeatedKey(): EncodeError {
  return new EncodeError("duplicate_key", "a cbor map holds the same key twice");
}

/**
 * The entries of a data-section map from `from`, its first key that is not an integer, text or a
 * byte string, written as {@link writeValue} writes them. Each key that is not one is written by
 * {@link writeKey} into its own {@link KeyTokens}, whose interned number stands for it when the keys
 * are compared. Inside a key, `parent` is the key's tokens: the map's integer, text and byte-string
 * keys, its values, and the numbers of its other keys go into `parent`.
 *
 * @throws {@link EncodeError} `duplicate_key` when two keys of the map are one key.
 */
function writeEntriesWithCompositeKeys(out: ByteWriter, entries: CborMap, from: number, parent?: KeyTokens): void {
  const table = parent?.table ?? new Map<string, number>();
  const ids: (number | undefined)[] = new Array<number | undefined>(from).fill(undefined);
  for (let i = from; i < entries.length; i++) {
    const [key, item] = entries[i] as readonly [CborItem, CborItem];
    if (isPlainKey(key)) {
      writeEntryItem(out, key, parent);
      ids.push(undefined);
    } else {
      const tokens = new KeyTokens(table);
      writeKey(out, key, tokens);
      const id = tokens.id();
      parent?.key(id);
      ids.push(id);
    }
    writeEntryItem(out, item, parent);
  }
  if (repeatsKey(entries, ids)) throw repeatedKey();
}

function writeEntryItem(out: ByteWriter, value: CborItem, keys: KeyTokens | undefined): void {
  if (keys === undefined) writeValue(out, value, "data");
  else writeKey(out, value, keys);
}

/**
 * Appends `value`, an item in key position, as {@link writeCborItem} does, and gives each of its
 * items to `keys` once.
 */
function writeKey(out: ByteWriter, value: CborItem, keys: KeyTokens): void {
  checkItem(value);
  switch (value.kind) {
    case "array":
      writeHead(out, ARRAY, BigInt(value.items.length));
      keys.item(OPEN_ARRAY);
      for (const item of value.items) writeKey(out, item, keys);
      return keys.close(CLOSE_ARRAY);
    case "map":
      writeHead(out, MAP, BigInt(value.entries.length));
      keys.item(OPEN_MAP);
      writeEntriesWithCompositeKeys(out, value.entries, 0, keys);
      return keys.close(CLOSE_MAP);
    case "tag":
      writeHead(out, TAG, value.tag);
      keys.item(tagToken(value.tag));
      return writeKey(out, value.item, keys);
    default:
      writeValue(out, value, "data");
      return keys.item(leafToken(value));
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
 * The values it builds cost, in all, at most `maxDecoded` bytes (spec 12.3), counted as it reads
 * and refused as `over_budget` at the first value that would pass it, before that value is built.
 * Each value, a map key and each tag in a run of tags included, costs {@link VALUE_COST}, and a
 * text or byte string costs its length in bytes on top of that, chunk by chunk when its length is
 * indefinite. The 32 bytes are spec 12.3's accounting unit for each value, map key and tag, not
 * the size of a JavaScript object, and `pavia-proto` asserts that its `Value` fits in it; so the
 * shapes spec 12.3 prices exactly for every receiver cost the same here as there. The check for a
 * repeated key is charged while it runs, as spec 12.3 lets a receiver: a 32-byte record for each
 * key of a map past 16 keys, as `pavia-proto` charges, the copy of each byte-string key it compares
 * through a set, and the tokens of each key that is not an integer, text or a byte string, held
 * until the map that holds the key has been read. So a map whose byte-string keys go through a
 * set, or that has such keys, may be refused here at a smaller limit than in `pavia-proto`, which
 * copies no key and charges an 8-byte digest for each such key instead of its tokens. A
 * definite-length array or map whose declared length cannot fit in what is left is refused at its
 * header, before one of its elements is read, after the check that the remaining bytes can hold
 * that many elements.
 *
 * @throws the error `fail` returns for the first rule that fails, with the same reasons as
 * {@link decodeHeader} but `not_a_map`, `too_large`, `tag` and `indefinite_length`, and
 * `over_budget` besides.
 * @throws RangeError when `maxDepth` or `maxDecoded` is not a non-negative integer.
 */
export function decodeCborItem(
  bytes: Uint8Array,
  maxDepth: number,
  maxDecoded: number,
  fail: (reason: HeaderErrorReason) => Error,
): CborItem {
  checkLimit("maxDecoded", maxDecoded);
  const reader = new Reader(bytes, depthLimit(maxDepth), true, fail, maxDecoded);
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
    private remaining = Number.POSITIVE_INFINITY,
  ) {}

  /**
   * Spends `bytes` of what a data section may still decode to, refusing when they are more than
   * is left. A header has no limit, and its `remaining` stays infinite.
   */
  private charge(bytes: number): void {
    this.remaining -= bytes;
    if (this.remaining < 0) throw this.fail("over_budget");
  }

  /**
   * After the head of a definite array or map of `length` entries, of `values` items each: refuses
   * a length the bytes left cannot hold as `malformed`, as for a header, then one that the limit
   * cannot hold as `over_budget`, before any entry is read. A header is not counted.
   */
  private declared(length: bigint, values: number): void {
    if (!this.data) return;
    const left = this.bytes.length - this.pos;
    if (length > BigInt(Math.floor(left / values))) throw this.fail("malformed");
    if (Number(length) * values * VALUE_COST > this.remaining) throw this.fail("over_budget");
  }

  deeper(depth: number): number {
    if (depth + 1 > this.maxDepth) throw this.fail("too_deep");
    return depth + 1;
  }

  /**
   * Reads a map of definite length, refusing a key twice (spec 12.3), in a header as in a data
   * section: integer, text and byte-string keys by value, until a key of another kind hands the
   * rest of the map to {@link entriesWithCompositeKeys}. A map of one entry cannot repeat a key and
   * no key reads its key's number, so its key, of any kind, is read without {@link KeyTokens}.
   */
  map(depth: number, tags = 0): CborMap {
    const length = this.head();
    this.declared(length, 2);
    const entries: (readonly [CborItem, CborItem])[] = [];
    for (let i = 0n; i < length; i++) {
      if (this.atCompositeKey() && length !== 1n) {
        return this.entriesWithCompositeKeys(depth, tags, length - i, entries);
      }
      entries.push([this.value(depth, tags), this.value(depth, tags)]);
    }
    this.checkKeys(entries);
    return entries;
  }

  /**
   * Refuses `entries` when two of their keys are one key (spec 12.3). What the check sets aside is
   * charged while it runs and given back after: the {@link keyRecords} of a map past
   * {@link PAIRWISE_KEYS} keys, as `pavia-proto` charges them, and, when the keys go into a
   * {@link KeySet}, the copy of each byte-string key it compares by. `ids` holds the numbers of a
   * map's composite keys, and is left out for a map with none.
   */
  private checkKeys(entries: CborMap, ids?: readonly (number | undefined)[]): void {
    const pooled = ids !== undefined || entries.length > PAIRWISE_KEYS;
    const held = keyRecords(entries.length) + (pooled ? byteKeyLengths(entries) : 0);
    this.charge(held);
    const repeated = ids === undefined ? repeatsPlainKey(entries) : repeatsKey(entries, ids);
    this.remaining += held;
    if (repeated) throw this.fail("duplicate_key");
  }

  /** What the tokens of the composite keys read so far hold, charged until their table goes. */
  private keyTokenBytes = 0;

  /**
   * Charges the tokens a {@link KeyTokens} appends for a composite key: its table keeps them until
   * the outermost map that owns the table has been read.
   */
  private readonly spendOnKeys = (bytes: number): void => {
    this.charge(bytes);
    this.keyTokenBytes += bytes;
  };

  /** Whether the item at the reader's position is a map key that is not an integer, text or a byte string. */
  private atCompositeKey(): boolean {
    return (this.bytes[this.pos] ?? 0) >> 5 > TEXT;
  }

  /**
   * The rest of a map, `remaining` entries or up to its break when `undefined`, after `entries`.
   * Each key that is not an integer, text or a byte string is read by {@link key} into its own
   * {@link KeyTokens}, whose interned number stands for it when the keys are compared. Inside a key,
   * `parent` is the key's tokens: the map's integer, text and byte-string keys, its values, and the
   * numbers of its other keys go into `parent`.
   */
  private entriesWithCompositeKeys(
    depth: number,
    tags: number,
    remaining: bigint | undefined,
    entries: (readonly [CborItem, CborItem])[],
    parent?: KeyTokens,
  ): CborMap {
    const table = parent?.table ?? new Map<string, number>();
    const tokensBefore = this.keyTokenBytes;
    const ids: (number | undefined)[] = new Array<number | undefined>(entries.length).fill(undefined);
    for (let i = 0n; remaining === undefined ? !this.atBreak() : i < remaining; i++) {
      let key: CborItem;
      if (this.atCompositeKey()) {
        const tokens = new KeyTokens(table, this.spendOnKeys);
        key = this.key(depth, tags, tokens);
        const id = tokens.id();
        parent?.key(id);
        ids.push(id);
      } else {
        key = this.entryItem(depth, tags, parent);
        ids.push(undefined);
      }
      entries.push([key, this.entryItem(depth, tags, parent)]);
    }
    this.checkKeys(entries, ids);
    if (parent === undefined) {
      this.remaining += this.keyTokenBytes - tokensBefore;
      this.keyTokenBytes = tokensBefore;
    }
    return entries;
  }

  private entryItem(depth: number, tags: number, keys: KeyTokens | undefined): CborItem {
    return keys === undefined ? this.value(depth, tags) : this.key(depth, tags, keys);
  }

  /**
   * The item at the reader's position, in key position, as {@link value} reads it, each of its
   * items given to `keys` once: arrays, maps and tags here, and every other item, which has no
   * children, read by {@link value} and then given.
   */
  private key(depth: number, tags: number, keys: KeyTokens): CborItem {
    const first = this.bytes[this.pos];
    if (first === undefined) throw this.fail("malformed");
    const major = first >> 5;
    const info = first & 0x1f;
    if (major === TAG && info < 28) {
      if (!this.data) throw this.fail("tag");
      if (tags === this.maxDepth) throw this.fail("too_deep");
      this.charge(VALUE_COST);
      const tag = this.head();
      keys.item(tagToken(tag));
      return { kind: "tag", tag, item: this.key(depth, tags + 1, keys) };
    }
    if ((major === ARRAY || major === MAP) && (info < 28 || info === 31)) {
      if (info === 31 && !this.data) throw this.fail("indefinite_length");
      this.charge(VALUE_COST);
      const inner = this.deeper(depth);
      const length = info === 31 ? this.skipIndefinite() : this.head();
      if (length !== undefined) this.declared(length, major === MAP ? 2 : 1);
      if (major === MAP) {
        keys.item(OPEN_MAP);
        const entries = this.entriesWithCompositeKeys(inner, tags, length, [], keys);
        keys.close(CLOSE_MAP);
        return { kind: "map", entries };
      }
      keys.item(OPEN_ARRAY);
      const items: CborItem[] = [];
      for (let i = 0n; length === undefined ? !this.atBreak() : i < length; i++) {
        items.push(this.key(inner, tags, keys));
      }
      keys.close(CLOSE_ARRAY);
      return { kind: "array", items };
    }
    const item = this.value(depth, tags) as Leaf;
    keys.leaf(item);
    return item;
  }

  private skipIndefinite(): undefined {
    this.pos++;
    return undefined;
  }

  private indefinite(major: number, depth: number, tags: number): CborItem {
    this.pos++;
    this.charge(VALUE_COST);
    switch (major) {
      case BYTES: {
        const out = new ByteWriter();
        while (!this.atBreak()) out.bytes(this.chunked(BYTES));
        return { kind: "bytes", value: out.finish() };
      }
      case TEXT: {
        let text = "";
        while (!this.atBreak()) {
          const part = textOfUtf8(this.chunked(TEXT));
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
        while (!this.atBreak()) {
          if (this.atCompositeKey()) {
            return { kind: "map", entries: this.entriesWithCompositeKeys(inner, tags, undefined, entries) };
          }
          entries.push([this.value(inner, tags), this.value(inner, tags)]);
        }
        this.checkKeys(entries);
        return { kind: "map", entries };
      }
    }
  }

  private chunk(major: number): Uint8Array {
    const head = this.bytes[this.pos] as number;
    if (head >> 5 !== major || (head & 0x1f) >= 28) throw this.fail("malformed");
    return this.take(this.head());
  }

  /** The next chunk of an indefinite string, its length spent before it is copied. */
  private chunked(major: number): Uint8Array {
    const chunk = this.chunk(major);
    this.charge(chunk.length);
    return chunk;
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
      this.charge(VALUE_COST);
      const tag = this.head();
      return { kind: "tag", tag, item: this.value(depth, tags + 1) };
    }
    this.charge(VALUE_COST);
    switch (major) {
      case UNSIGNED:
        return { kind: "uint", value: this.head() };
      case NEGATIVE:
        return { kind: "nint", value: this.head() };
      case BYTES: {
        const value = this.take(this.spent(this.head()));
        return { kind: "bytes", value: this.data ? value.slice() : value };
      }
      case TEXT: {
        const value = textOfUtf8(this.take(this.spent(this.head())));
        if (value === undefined) throw this.fail("malformed");
        return { kind: "text", value };
      }
      case ARRAY: {
        const inner = this.deeper(depth);
        const length = this.head();
        this.declared(length, 1);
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

  /**
   * Spends the `length` of a string's head, after the check `take` makes that the bytes hold it, so
   * a length the bytes cannot hold stays `malformed`. A header is not counted.
   */
  private spent(length: bigint): bigint {
    if (!this.data) return length;
    if (length > BigInt(this.bytes.length - this.pos)) throw this.fail("malformed");
    this.charge(Number(length));
    return length;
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

/** The bytes of the byte-string keys of `entries`, which a {@link KeySet} copies to compare them. */
function byteKeyLengths(entries: CborMap): number {
  let length = 0;
  for (const [key] of entries) {
    if (key.kind === "bytes") length += key.value.length;
  }
  return length;
}

/** Whether `key` is an integer, text or a byte string, a key compared by value. */
function isPlainKey(key: CborItem): boolean {
  const kind = (key as { readonly kind?: unknown } | null | undefined)?.kind;
  return kind === "uint" || kind === "nint" || kind === "text" || kind === "bytes";
}

/**
 * Whether two keys of `entries`, all integers, text or byte strings, are one key. A map of up to
 * {@link PAIRWISE_KEYS} entries compares each pair in place, with no allocation; a larger one goes
 * through {@link repeatsKey}. Each key's kind and value are read once before the loop that compares
 * it with the keys before it, and values compare before kinds: with node 24, that cut the
 * instructions per pass of `data/decode/cbor_orders` by 0.8% and of `data/decode/cbor_orders_typed`
 * by 0.9%, against comparing the kinds of each pair first in a function of its own.
 */
function repeatsPlainKey(entries: CborMap): boolean {
  if (entries.length > PAIRWISE_KEYS) return repeatsKey(entries, []);
  for (let i = 1; i < entries.length; i++) {
    const { kind, value } = plainKeyAt(entries, i);
    for (let j = 0; j < i; j++) {
      const earlier = plainKeyAt(entries, j);
      if (
        kind === "bytes"
          ? earlier.kind === "bytes" && compareBytes(earlier.value, value) === 0
          : earlier.value === value && earlier.kind === kind
      ) {
        return true;
      }
    }
  }
  return false;
}

type PlainKey = Extract<CborItem, { readonly kind: "uint" | "nint" | "text" | "bytes" }>;

function plainKeyAt(entries: CborMap, index: number): PlainKey {
  return (entries[index] as readonly [CborItem, CborItem])[0] as PlainKey;
}

/**
 * Whether two keys of `entries` are one key: integers, text and byte strings by value, whatever
 * width or chunks encoded them, and each other key by `ids`, its interned {@link KeyTokens} number
 * by index. Each kind of key is a group of its own, so keys of two kinds never compare equal.
 */
function repeatsKey(entries: CborMap, ids: readonly (number | undefined)[]): boolean {
  const seen = new KeySet();
  for (let i = 0; i < entries.length; i++) {
    const id = ids[i];
    const key = (entries[i] as readonly [CborItem, CborItem])[0];
    if (!(id === undefined ? addPlainKey(seen, key) : seen.add(COMPOSITE_KEY, id))) return true;
  }
  return false;
}

/** Adds an integer, text or byte-string key to `seen` in the group of its kind; false when the map already holds it. */
function addPlainKey(seen: KeySet, key: CborItem): boolean {
  switch (key.kind) {
    case "uint":
      return seen.add(UINT_KEY, key.value);
    case "nint":
      return seen.add(NINT_KEY, key.value);
    case "text":
      return seen.add(TEXT_KEY, key.value);
    default:
      return seen.add(BYTES_KEY, bytesId((key as { readonly value: Uint8Array }).value));
  }
}

const UINT_KEY = 0;
const NINT_KEY = 1;
const TEXT_KEY = 2;
const BYTES_KEY = 3;
const COMPOSITE_KEY = 4;

/**
 * The ids of one map's keys, each in the group of its kind, to find one twice: the first
 * {@link PAIRWISE_KEYS} are compared one by one, the rest through a set per group.
 */
class KeySet {
  private readonly groups: number[] = [];
  private readonly ids: (bigint | string | number)[] = [];
  private sets: (Set<bigint | string | number> | undefined)[] | undefined;

  /** Adds `id` to `group`; false when the map already holds it there. */
  add(group: number, id: bigint | string | number): boolean {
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
        this.setOf(this.groups[i] as number).add(this.ids[i] as bigint | string | number);
      }
    }
    const set = this.setOf(group);
    if (set.has(id)) return false;
    set.add(id);
    return true;
  }

  private setOf(group: number): Set<bigint | string | number> {
    const sets = this.sets as (Set<bigint | string | number> | undefined)[];
    return (sets[group] ??= new Set());
  }
}

/**
 * The longest byte string {@link bytesId} turns into a string through `String.fromCharCode`.
 * Counted in instructions per string made and put in a `Map` (node 24, `perf stat`),
 * `fromCharCode` costs 1108 against 4118 for {@link LATIN1} at 4 bytes and 10487 against 11027 at
 * 160; at 192 bytes latin1 is cheaper, 11865 against 12427.
 */
export const CHAR_CODE_BYTES = 160;

/**
 * `bytes` as a string that two byte strings share only when they are equal, made without a loop
 * per byte: up to {@link CHAR_CODE_BYTES} bytes by `String.fromCharCode` (each byte the code point
 * of its value), longer ones by one {@link LATIN1} decode. Equal byte strings have one length and
 * so take one path, and strings from the two paths differ in length.
 */
function bytesId(bytes: Uint8Array): string {
  if (bytes.length <= CHAR_CODE_BYTES) return String.fromCharCode.apply(null, bytes as unknown as number[]);
  return LATIN1.decode(bytes);
}

/**
 * WHATWG maps the `latin1` label to windows-1252, which decodes each of the 256 bytes to a code
 * point of its own, so two byte strings decode to one string only when they are equal.
 */
const LATIN1 = new TextDecoder("latin1");

/** An item with no children, which {@link leafToken} gives one token. */
type Leaf = Exclude<CborItem, { readonly kind: "array" | "map" | "tag" }>;

const OPEN_ARRAY = "[";
const CLOSE_ARRAY = "]";
const OPEN_MAP = "{";
const CLOSE_MAP = "}";
const NAN_BITS = "7ff8000000000000";
/** The tokens of the unsigned integers below 256, made once, as {@link leafToken} writes them. */
const SMALL_UINT_TOKENS: readonly string[] = Array.from({ length: 256 }, (_, n) => `u${n.toString(16)},`);

/**
 * The token of `leaf` under the key rule of spec 12.3: a mark of its kind, then integers by value
 * and floats by their bits, every NaN one value and 0 and -0 apart, each ended by a comma, and text
 * and byte strings by their length and then their contents, whatever chunks held them.
 */
function leafToken(leaf: Leaf): string {
  switch (leaf.kind) {
    case "uint":
      return leaf.value < 256n ? (SMALL_UINT_TOKENS[Number(leaf.value)] as string) : `u${leaf.value.toString(16)},`;
    case "nint":
      return `n${leaf.value.toString(16)},`;
    case "text":
      return `${lengthMark("t", leaf.value.length)}${leaf.value}`;
    case "bytes":
      return `${lengthMark("b", leaf.value.length)}${bytesId(leaf.value)}`;
    case "float":
      return `f${floatBits(leaf.value)},`;
    case "bool":
      return leaf.value ? "T" : "F";
    case "null":
      return "N";
    case "undefined":
      return "U";
    case "simple":
      return `s${leaf.value},`;
  }
}

/** The start of the token of a text or byte string: its kind's mark and its length. */
function lengthMark(mark: "t" | "b", length: number): string {
  return `${mark}${length}:`;
}

function tagToken(tag: bigint): string {
  return `g${tag.toString(16)},`;
}

function floatBits(x: number): string {
  if (Number.isNaN(x)) return NAN_BITS;
  SCRATCH.setFloat64(0, x);
  return SCRATCH.getBigUint64(0).toString(16);
}

/**
 * The canonical tokens of one map key that is not an integer, text or a byte string, under the key
 * rule of spec 12.3, and the number `table` gives them. Each item of the key appends its token once:
 * a leaf as {@link leafToken}, an array as `[`, its items and `]`, a map as `{`, each entry's key and
 * value and `}`, in the order held, and a tag as its number and then its content. A key nested in
 * this one appends its own number, so no item is walked twice however deep it sits. Every token is
 * delimited, so two keys are one key exactly when their tokens are equal, and so when their numbers
 * are; the engine's own `Map` does the hashing.
 *
 * Cost: one string per such key, holding each item of the key once, and one `Map` lookup per such
 * key; nothing for maps whose keys are all integers, text or byte strings.
 */
export class KeyTokens {
  private tokens = "";

  constructor(
    /** The numbers of the keys of one decode or write, shared by every key nested in them. */
    readonly table: Map<string, number>,
    /** Pays for each token, in its UTF-16 length, before it is appended: a decoder's budget. */
    private readonly spend: (length: number) => void = () => {},
  ) {}

  /** Appends the token of the next item of the key. */
  item(token: string): void {
    this.spend(token.length);
    this.tokens += token;
  }

  /**
   * Appends the token of a leaf, as {@link leafToken} writes it. A text or byte string, whose token
   * grows with it, is spent for before its token is built; another leaf's token is at most 18
   * characters, built and then spent for.
   */
  leaf(leaf: Leaf): void {
    if (leaf.kind !== "text" && leaf.kind !== "bytes") {
      this.item(leafToken(leaf));
      return;
    }
    const mark = lengthMark(leaf.kind === "text" ? "t" : "b", leaf.value.length);
    this.spend(mark.length + leaf.value.length);
    this.tokens += mark + (leaf.kind === "text" ? leaf.value : bytesId(leaf.value));
  }

  /** Appends the end of an array or a map. */
  close(token: string): void {
    this.spend(token.length);
    this.tokens += token;
  }

  /** Appends the number of a key nested in this one. */
  key(id: number): void {
    const token = `k${id},`;
    this.spend(token.length);
    this.tokens += token;
  }

  /** The number of the key: the same for two keys exactly when their tokens are equal. */
  id(): number {
    let id = this.table.get(this.tokens);
    if (id === undefined) {
      id = this.table.size;
      this.table.set(this.tokens, id);
    }
    return id;
  }
}

function fromHalf(bits: number): number {
  const sign = bits & 0x8000 ? -1 : 1;
  const exponent = (bits >> 10) & 0x1f;
  const fraction = bits & 0x3ff;
  if (exponent === 0) return sign * fraction * 2 ** -24;
  if (exponent === 0x1f) return fraction === 0 ? sign * Infinity : NaN;
  return sign * (1024 + fraction) * 2 ** (exponent - 25);
}
