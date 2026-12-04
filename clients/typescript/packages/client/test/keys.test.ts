import { describe, expect, it, vi } from "vitest";
import { ByteWriter } from "../src/bytes.js";
import { CHAR_CODE_BYTES, KeyTokens, writeCborItem } from "../src/cbor.js";
import {
  type CborItem,
  DataError,
  decodeData,
  decodeHeader,
  encodeData,
  EncodeError,
  type Types,
} from "../src/index.js";
import {
  chainedKey,
  concat,
  dataError,
  encodeError,
  hexToBytes,
  ladderKey,
  mulberry32,
  nearDuplicateKeys,
  protocolError,
  residues,
  treeKey,
} from "./support.js";

const TYPES: Types = {};
const NULL: CborItem = { kind: "null" };

function hex(bytes: Uint8Array): string {
  return [...bytes].map((b) => b.toString(16).padStart(2, "0")).join(" ");
}

function written(item: CborItem): string {
  const out = new ByteWriter();
  writeCborItem(out, item);
  return hex(out.finish());
}

function isPlainKey(item: CborItem): boolean {
  return item.kind === "uint" || item.kind === "nint" || item.kind === "text" || item.kind === "bytes";
}

function itemsIn(item: CborItem): number {
  switch (item.kind) {
    case "array":
      return item.items.reduce((n, child) => n + itemsIn(child), 1);
    case "map":
      return item.entries.reduce((n, [key, value]) => n + itemsIn(key) + itemsIn(value), 1);
    case "tag":
      return 1 + itemsIn(item.item);
    default:
      return 1;
  }
}

/**
 * The items of `item` in key position, written with definite lengths: every item of each map key
 * that is not an integer, text or a byte string, in a map of two or more entries, counted once
 * however deep it sits. The key of a map of one entry is walked for the maps inside it.
 */
function itemsInKeys(item: CborItem): number {
  switch (item.kind) {
    case "array":
      return item.items.reduce((n, child) => n + itemsInKeys(child), 0);
    case "map": {
      const inKey = (key: CborItem): number =>
        isPlainKey(key) ? 0 : item.entries.length === 1 ? itemsInKeys(key) : itemsIn(key);
      return item.entries.reduce((n, [key, value]) => n + inKey(key) + itemsInKeys(value), 0);
    }
    case "tag":
      return itemsInKeys(item.item);
    default:
      return 0;
  }
}

const HELLO_WITH_KEY_99 = "a4 0e 81 01 10 81 64 63 62 6f 72 12 81 65 63 61 6c 6c 73 18 63";

function headerWithKey99(value: CborItem): Uint8Array {
  return concat([hexToBytes(HELLO_WITH_KEY_99), encodeData("any", TYPES, value, "cbor")]);
}

function order(index: number): CborItem {
  const text = (value: string): CborItem => ({ kind: "text", value });
  return {
    kind: "map",
    entries: [
      [text("id"), { kind: "uint", value: BigInt(index) }],
      [text("sku"), text(`SKU-${index}`)],
      [text("price"), { kind: "float", value: index * 1.25 }],
      [text("paid"), { kind: "bool", value: index % 2 === 0 }],
    ],
  };
}

/** How many items `run` hands to {@link KeyTokens}: leaves, arrays, maps and tags, each a call. */
function counted(run: () => unknown): number {
  const item = vi.spyOn(KeyTokens.prototype, "item");
  try {
    run();
    return item.mock.calls.length;
  } finally {
    item.mockRestore();
  }
}

describe("the work of the duplicate-key check", () => {
  const array = (count: number): CborItem => ({ kind: "array", items: residues(count) });
  const shapes: readonly { name: string; value: CborItem; maxDepth: number }[] = [
    { name: "near duplicates", value: nearDuplicateKeys(16, 64), maxDepth: 16 },
    { name: "ladder", value: ladderKey(15, array(512), 3), maxDepth: 16 },
    { name: "ladder to the ceiling", value: ladderKey(126, array(64), 3), maxDepth: 127 },
    { name: "tree", value: treeKey(8), maxDepth: 16 },
  ];

  it("takes each item in key position once, decoding and encoding", () => {
    for (const { name, value, maxDepth } of shapes) {
      const limits = { maxDepth };
      const expected = itemsInKeys(value);
      expect(expected, name).toBeGreaterThan(0);
      let bytes: Uint8Array = new Uint8Array();
      if (maxDepth > 16) {
        const out = new ByteWriter();
        writeCborItem(out, value);
        bytes = out.finish();
        expect(encodeError(() => encodeData("any", TYPES, value, "cbor")).kind, `${name}: encode`).toBe("too_deep");
      } else {
        const encoded = counted(() => (bytes = encodeData("any", TYPES, value, "cbor")));
        expect(encoded, `${name}: encode`).toBe(expected);
      }
      expect(counted(() => decodeData("any", TYPES, bytes, "cbor", limits)), `${name}: decode`).toBe(expected);
    }
  });

  it("takes each item in key position once in a header", () => {
    for (const value of [chainedKey(14, array(512)), nearDuplicateKeys(16, 64), ladderKey(14, array(512), 3)]) {
      const header = headerWithKey99(value);
      expect(counted(() => decodeHeader(header))).toBe(itemsInKeys(value));
    }
  });

  it("takes nothing for maps of integer, text and byte-string keys", () => {
    const orders: CborItem = {
      kind: "map",
      entries: [
        [{ kind: "text", value: "page" }, { kind: "uint", value: 1n }],
        [{ kind: "text", value: "items" }, { kind: "array", items: Array.from({ length: 20 }, (_, i) => order(i)) }],
      ],
    };
    let bytes: Uint8Array = new Uint8Array();
    expect(counted(() => (bytes = encodeData("any", TYPES, orders, "cbor")))).toBe(0);
    expect(counted(() => decodeData("any", TYPES, bytes, "cbor"))).toBe(0);
    expect(counted(() => decodeHeader(hexToBytes("a3 01 00 61 61 00 41 00 00")))).toBe(0);
  });

  it("takes nothing from the key of a definite one-entry map outside keys", () => {
    for (const [name, value] of [
      ["chain", chainedKey(15, array(512))],
      ["large", chainedKey(1, array(512))],
    ] as const) {
      let bytes: Uint8Array = new Uint8Array();
      expect(counted(() => (bytes = encodeData("any", TYPES, value, "cbor"))), `${name}: encode`).toBe(0);
      expect(counted(() => decodeData("any", TYPES, bytes, "cbor")), `${name}: decode`).toBe(0);
    }
    const chainHeader = headerWithKey99(chainedKey(14, array(512)));
    expect(counted(() => decodeHeader(chainHeader)), "header").toBe(0);
    const key = array(8);
    const indefinite = hexToBytes(`bf ${hex(encodeData("any", TYPES, key, "cbor"))} f6 ff`);
    expect(counted(() => decodeData("any", TYPES, indefinite, "cbor")), "indefinite").toBe(itemsIn(key));
    const lone = chainedKey(1, key);
    const pair: CborItem = {
      kind: "map",
      entries: [
        [lone, NULL],
        [array(0), NULL],
      ],
    };
    const inPair = itemsIn(lone) + 1;
    let bytes: Uint8Array = new Uint8Array();
    expect(counted(() => (bytes = encodeData("any", TYPES, pair, "cbor"))), "a key: encode").toBe(inPair);
    expect(counted(() => decodeData("any", TYPES, bytes, "cbor")), "a key: decode").toBe(inPair);
    const pairHeader = headerWithKey99(pair);
    expect(counted(() => decodeHeader(pairHeader)), "a key: header").toBe(inPair);
  });

  it("refuses a reserved simple value or a level too deep in the key of a one-entry map", () => {
    const lone = (key: CborItem): CborItem => ({ kind: "map", entries: [[key, NULL]] });
    const arrays = (depth: number): CborItem => {
      let item: CborItem = NULL;
      for (let level = 0; level < depth; level++) item = { kind: "array", items: [item] };
      return item;
    };
    const reserved = lone({
      kind: "array",
      items: [
        { kind: "uint", value: 1n },
        { kind: "simple", value: 24 },
      ],
    });
    const encode = (value: CborItem): string =>
      outcomeOf(() => encodeData("any", TYPES, value, "cbor"));
    expect([reserved, lone(arrays(15)), lone(arrays(16))].map(encode)).toEqual([
      "reserved_simple_value",
      "accepted",
      "too_deep",
    ]);
  });
});

describe("the duplicate-key rule", () => {
  it("finds a key of a 16-entry map repeated at its end, in data and in a header", () => {
    const keys = Array.from({ length: 16 }, (_, i): CborItem =>
      i % 2 === 0 ? { kind: "uint", value: BigInt(i) } : { kind: "text", value: `k${i}` },
    );
    const mapOf = (list: CborItem[]): CborItem => ({ kind: "map", entries: list.map((key) => [key, NULL]) });
    expect(() => decodeHeader(encodeData("any", TYPES, mapOf(keys), "cbor"))).not.toThrow();
    for (const first of [0, 7]) {
      const repeated = [...keys];
      repeated[15] = keys[first] as CborItem;
      const label = `15 repeats ${first}`;
      expect(encodeError(() => encodeData("any", TYPES, mapOf(repeated), "cbor")).kind, label).toBe("duplicate_key");
      const parts = repeated.map((key) => `${hex(encodeData("any", TYPES, key, "cbor"))} f6`);
      const bytes = hexToBytes(`b0 ${parts.join(" ")}`);
      expect(dataError(() => decodeData("any", TYPES, bytes, "cbor")).reason, label).toBe("duplicate_key");
      expect(protocolError(() => decodeHeader(bytes)).reason, label).toBe("duplicate_key");
    }
  });

  it("writes no map with two NaN keys, whatever their payloads", () => {
    const view = new DataView(new ArrayBuffer(8));
    view.setBigUint64(0, 0xfff0_0000_0000_0001n);
    const payload = view.getFloat64(0);
    expect(Number.isNaN(payload)).toBe(true);
    for (const [a, b] of [
      [Number.NaN, Number.NaN],
      [Number.NaN, payload],
    ]) {
      const value: CborItem = {
        kind: "map",
        entries: [
          [{ kind: "float", value: a as number }, NULL],
          [{ kind: "float", value: b as number }, NULL],
        ],
      };
      expect(encodeError(() => encodeData("any", TYPES, value, "cbor")).kind).toBe("duplicate_key");
      const inArrays: CborItem = {
        kind: "map",
        entries: [
          [{ kind: "array", items: [{ kind: "float", value: a as number }] }, NULL],
          [{ kind: "array", items: [{ kind: "float", value: b as number }] }, NULL],
        ],
      };
      expect(encodeError(() => encodeData("any", TYPES, inArrays, "cbor")).kind).toBe("duplicate_key");
    }
  });

  it("tells apart byte-string keys that differ in their last byte, on both sides of the switch to latin1", () => {
    for (const length of [1, CHAR_CODE_BYTES, CHAR_CODE_BYTES + 1]) {
      const keys = Array.from({ length: 256 }, (_, b) => {
        const key = new Uint8Array(length).fill(0x80);
        key[length - 1] = b;
        return key;
      });
      for (const wrapped of [false, true]) {
        const keyOf = (key: Uint8Array): CborItem => {
          const bytes: CborItem = { kind: "bytes", value: key };
          return wrapped ? { kind: "array", items: [bytes] } : bytes;
        };
        const label = `${length} bytes${wrapped ? " in an array" : ""}`;
        const map: CborItem = { kind: "map", entries: keys.map((key) => [keyOf(key), NULL]) };
        const id = vi.spyOn(KeyTokens.prototype, "id");
        try {
          expect(decodeData("any", TYPES, encodeData("any", TYPES, map, "cbor"), "cbor"), label).toEqual(map);
          const ids = id.mock.results.map(({ value }) => value as number);
          expect(new Set(ids).size, label).toBe(wrapped ? 256 : 0);
        } finally {
          id.mockRestore();
        }
        const again = [...keys, keys[200] as Uint8Array];
        const repeated = again.map((key) => hex(encodeData("any", TYPES, keyOf(key), "cbor")));
        const bytes = hexToBytes(`b9 01 01 ${repeated.map((key) => `${key} f6`).join(" ")}`);
        expect(dataError(() => decodeData("any", TYPES, bytes, "cbor")).reason, label).toBe("duplicate_key");
        const twice: CborItem = { kind: "map", entries: [...map.entries, [keyOf(keys[200] as Uint8Array), NULL]] };
        expect(encodeError(() => encodeData("any", TYPES, twice, "cbor")).kind, label).toBe("duplicate_key");
      }
    }
    const zeros = (length: number): CborItem => ({ kind: "bytes", value: new Uint8Array(length) });
    for (const keyOf of [(k: CborItem): CborItem => k, (k: CborItem): CborItem => ({ kind: "array", items: [k] })]) {
      const keys = Array.from({ length: 17 }, (_, i) => keyOf(zeros(CHAR_CODE_BYTES - 8 + i)));
      const map: CborItem = { kind: "map", entries: keys.map((key) => [key, NULL]) };
      expect(decodeData("any", TYPES, encodeData("any", TYPES, map, "cbor"), "cbor")).toEqual(map);
    }
  });
});

type Random = () => number;

function pick<T>(random: Random, list: readonly T[]): T {
  return list[Math.floor(random() * list.length)] as T;
}

const UINTS = [0n, 1n, 23n, 24n, 255n, 256n, 65_535n, 65_536n, 0xffff_ffffn, 0x1_0000_0000n, (1n << 64n) - 1n];
const FLOATS = [0, -0, 1, -1, 1.5, 65_504, 2 ** -24, 0.1, 3.4028234663852886e38, 1e300, Infinity, -Infinity, NaN];
const TEXTS = ["", "a", "ab", "é", "a€😀"];
const SIMPLES = [0, 19, 32, 255];

function randomLeaf(random: Random): CborItem {
  switch (Math.floor(random() * 9)) {
    case 0:
      return { kind: "uint", value: pick(random, UINTS) };
    case 1:
      return { kind: "nint", value: pick(random, UINTS) };
    case 2:
    case 3:
      return { kind: "float", value: pick(random, FLOATS) };
    case 4:
      return { kind: "text", value: pick(random, TEXTS) };
    case 5:
      return {
        kind: "bytes",
        value: Uint8Array.from({ length: Math.floor(random() * 4) }, () => Math.floor(random() * 3)),
      };
    case 6:
      return { kind: "bool", value: random() < 0.5 };
    case 7:
      return random() < 0.5 ? NULL : { kind: "undefined" };
    default:
      return { kind: "simple", value: pick(random, SIMPLES) };
  }
}

/** A map key for entry `index` of a map, distinct from the keys of the other entries by construction. */
function distinctKey(random: Random, index: number, depth: number): CborItem {
  const n: CborItem = { kind: "uint", value: BigInt(index) };
  switch (Math.floor(random() * 4)) {
    case 0:
      return n;
    case 1:
      return { kind: "text", value: `k${index}` };
    case 2:
      return { kind: "array", items: [n, randomItem(random, depth - 1)] };
    default:
      return { kind: "map", entries: [[n, randomItem(random, depth - 1)]] };
  }
}

function randomItem(random: Random, depth: number): CborItem {
  if (depth <= 0 || random() < 0.35) return randomLeaf(random);
  const length = Math.floor(random() * 4);
  switch (Math.floor(random() * 3)) {
    case 0:
      return { kind: "array", items: Array.from({ length }, () => randomItem(random, depth - 1)) };
    case 1:
      return {
        kind: "map",
        entries: Array.from(
          { length },
          (_, i) => [distinctKey(random, i, depth), randomItem(random, depth - 1)] as const,
        ),
      };
    default:
      return { kind: "tag", tag: pick(random, [0n, 1n, 24n, 0x1_0000_0000n]), item: randomItem(random, depth - 1) };
  }
}

function hexOf(bytes: Iterable<number>): string {
  return [...bytes].map((b) => b.toString(16).padStart(2, "0")).join(" ");
}

/** A CBOR head of major type `major` and argument `n`, in a width at least as wide as `n` needs, picked at random. */
function head(random: Random, major: number, n: bigint): string {
  const widths = [n < 24n ? 0 : -1, n < 0x100n ? 1 : -1, n < 0x1_0000n ? 2 : -1, n < 0x1_0000_0000n ? 4 : -1, 8];
  const width = pick(
    random,
    widths.filter((w) => w >= 0),
  );
  if (width === 0) return hexOf([major * 32 + Number(n)]);
  const info = { 1: 24, 2: 25, 4: 26, 8: 27 }[width] as number;
  const bytes = Array.from({ length: width }, (_, i) => Number((n >> BigInt(8 * (width - 1 - i))) & 0xffn));
  return hexOf([major * 32 + info, ...bytes]);
}

function chunks<T>(random: Random, parts: readonly T[]): T[][] {
  const out: T[][] = [];
  let at = 0;
  while (at < parts.length || random() < 0.2) {
    const length = Math.floor(random() * (parts.length - at + 1));
    out.push(parts.slice(at, at + length));
    at += length;
  }
  return out;
}

function floatHex(random: Random, x: number): string {
  const view = new DataView(new ArrayBuffer(8));
  if (Number.isNaN(x)) {
    const sign = random() < 0.5;
    switch (Math.floor(random() * 3)) {
      case 0:
        view.setUint16(0, (sign ? 0x8000 : 0) | 0x7c00 | (1 + Math.floor(random() * 0x3ff)));
        return `f9 ${hexOf(new Uint8Array(view.buffer, 0, 2))}`;
      case 1:
        view.setUint32(0, ((sign ? 0x8000_0000 : 0) | 0x7f80_0000 | (1 + Math.floor(random() * 0x7f_ffff))) >>> 0);
        return `fa ${hexOf(new Uint8Array(view.buffer, 0, 4))}`;
      default: {
        const payload = BigInt(1 + Math.floor(random() * 0xfff_ffff));
        view.setBigUint64(0, (sign ? 1n << 63n : 0n) | 0x7ff0_0000_0000_0000n | payload);
        return `fb ${hexOf(new Uint8Array(view.buffer, 0, 8))}`;
      }
    }
  }
  const forms: string[] = [];
  const shortest = hex(encodeData("any", TYPES, { kind: "float", value: x }, "cbor"));
  if (shortest.startsWith("f9")) forms.push(shortest);
  if (Math.fround(x) === x) {
    view.setFloat32(0, x);
    forms.push(`fa ${hexOf(new Uint8Array(view.buffer, 0, 4))}`);
  }
  view.setFloat64(0, x);
  forms.push(`fb ${hexOf(new Uint8Array(view.buffer, 0, 8))}`);
  return pick(random, forms);
}

/** `item` in one of its CBOR encodings, picked at random: head widths, float widths, NaN payloads and chunkings. */
function encodingOf(random: Random, item: CborItem): string {
  const indefinite = random() < 0.3;
  switch (item.kind) {
    case "uint":
      return head(random, 0, item.value);
    case "nint":
      return head(random, 1, item.value);
    case "bytes": {
      if (!indefinite) return `${head(random, 2, BigInt(item.value.length))} ${hexOf(item.value)}`.trim();
      const parts = chunks(random, [...item.value]).map((c) => `${head(random, 2, BigInt(c.length))} ${hexOf(c)}`);
      return `5f ${parts.join(" ")} ff`;
    }
    case "text": {
      const utf8 = (s: string): Uint8Array => new TextEncoder().encode(s);
      if (!indefinite) return `${head(random, 3, BigInt(utf8(item.value).length))} ${hexOf(utf8(item.value))}`.trim();
      const parts = chunks(random, [...item.value]).map((c) => {
        const bytes = utf8(c.join(""));
        return `${head(random, 3, BigInt(bytes.length))} ${hexOf(bytes)}`;
      });
      return `7f ${parts.join(" ")} ff`;
    }
    case "array": {
      const items = item.items.map((child) => encodingOf(random, child));
      return indefinite ? `9f ${items.join(" ")} ff` : `${head(random, 4, BigInt(items.length))} ${items.join(" ")}`;
    }
    case "map": {
      const entries = item.entries.map(([k, v]) => `${encodingOf(random, k)} ${encodingOf(random, v)}`);
      if (indefinite) return `bf ${entries.join(" ")} ff`;
      return `${head(random, 5, BigInt(entries.length))} ${entries.join(" ")}`;
    }
    case "tag":
      return `${head(random, 6, item.tag)} ${encodingOf(random, item.item)}`;
    case "bool":
      return item.value ? "f5" : "f4";
    case "null":
      return "f6";
    case "undefined":
      return "f7";
    case "simple":
      return item.value < 24 ? hexOf([0xe0 + item.value]) : `f8 ${hexOf([item.value])}`;
    case "float":
      return floatHex(random, item.value);
  }
}

/**
 * `item` with one leaf changed to a near value. Map keys keep what makes them distinct: an integer
 * or text key, and the first item of an array key, which holds its index (see `distinctKey`).
 */
function nearOf(random: Random, item: CborItem): CborItem {
  const leaves = leavesIn(item);
  if (leaves === 0) return { kind: "array", items: [item] };
  let target = Math.floor(random() * leaves);
  const walk = (node: CborItem): CborItem => {
    switch (node.kind) {
      case "array":
        return { kind: "array", items: node.items.map(walk) };
      case "map":
        return { kind: "map", entries: node.entries.map(([k, v]) => [keyWalk(k), walk(v)]) };
      case "tag":
        return { kind: "tag", tag: node.tag, item: walk(node.item) };
      default:
        return target-- === 0 ? nearLeaf(random, node) : node;
    }
  };
  const keyWalk = (key: CborItem): CborItem => {
    if (key.kind === "map") return walk(key);
    if (key.kind !== "array") return key;
    const [index, ...rest] = key.items;
    return { kind: "array", items: [index as CborItem, ...rest.map(walk)] };
  };
  return walk(item);
}

function leavesIn(item: CborItem): number {
  switch (item.kind) {
    case "array":
      return item.items.reduce((n, child) => n + leavesIn(child), 0);
    case "map":
      return item.entries.reduce((n, [k, v]) => n + leavesInKey(k) + leavesIn(v), 0);
    case "tag":
      return leavesIn(item.item);
    default:
      return 1;
  }
}

function leavesInKey(key: CborItem): number {
  if (key.kind === "map") return leavesIn(key);
  if (key.kind !== "array") return 0;
  return key.items.slice(1).reduce((n, child) => n + leavesIn(child), 0);
}

function nearLeaf(random: Random, leaf: CborItem): CborItem {
  switch (leaf.kind) {
    case "uint":
    case "nint":
      return { kind: leaf.kind, value: leaf.value === 0n ? 1n : leaf.value - 1n };
    case "float":
      return { kind: "float", value: Object.is(leaf.value, 0) ? -0 : Number.isNaN(leaf.value) ? Infinity : 0 };
    case "text":
      return { kind: "text", value: `${leaf.value}a` };
    case "bytes":
      return { kind: "bytes", value: Uint8Array.of(...leaf.value, 0) };
    case "bool":
      return { kind: "bool", value: !leaf.value };
    default:
      return random() < 0.5 ? { kind: "simple", value: 0 } : { kind: "uint", value: 0n };
  }
}

/**
 * `accepted` when `run` returns, else the reason of the {@link DataError} or the kind of the
 * {@link EncodeError} it throws.
 */
function outcomeOf(run: () => unknown): string {
  try {
    run();
    return "accepted";
  } catch (error) {
    if (error instanceof DataError) return error.reason;
    if (error instanceof EncodeError) return error.kind;
    throw error;
  }
}

describe("the duplicate-key oracle", () => {
  const SEED = 0x5eed_0078;
  const CASES = 3000;

  it("finds a key twice exactly when the cbor writer gives both keys the same bytes", () => {
    const outcomes = { repeated: 0, distinct: 0 };
    for (let n = 0; n < CASES; n++) {
      const seed = SEED + n;
      const random = mulberry32(seed);
      const key = random() < 0.15 ? randomLeaf(random) : randomItem(random, 4);
      const other = random() < 0.5 ? key : nearOf(random, key);
      const first = encodingOf(random, key);
      const second = encodingOf(random, other);
      const label = `seed ${seed}: ${first} and ${second}`;
      const a = decodeData("any", TYPES, hexToBytes(first), "cbor") as CborItem;
      const b = decodeData("any", TYPES, hexToBytes(second), "cbor") as CborItem;
      const same = written(a) === written(b);
      outcomes[same ? "repeated" : "distinct"]++;
      const bytes = hexToBytes(`a2 ${first} 00 ${second} 01`);
      const map: CborItem = {
        kind: "map",
        entries: [
          [a, { kind: "uint", value: 0n }],
          [b, { kind: "uint", value: 1n }],
        ],
      };
      const expected = same ? "duplicate_key" : "accepted";
      const decode = outcomeOf(() => decodeData("any", TYPES, bytes, "cbor"));
      const encode = outcomeOf(() => encodeData("any", TYPES, map, "cbor"));
      expect({ decode, encode }, label).toEqual({ decode: expected, encode: expected });
    }
    expect(outcomes.repeated, `seeds ${SEED} to ${SEED + CASES - 1}`).toBeGreaterThan(CASES / 4);
    expect(outcomes.distinct, `seeds ${SEED} to ${SEED + CASES - 1}`).toBeGreaterThan(CASES / 4);
  });
});
