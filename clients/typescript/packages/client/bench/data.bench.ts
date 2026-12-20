/**
 * Benchmarks of the data codec's tag-path rule, simple-value check and duplicate-key check (spec
 * 12.3), on small maps, on maps of an indefinite length and on maps keyed by large and nested keys,
 * of typed decoding of a page of structs, and of the decoded-size limit (spec 12.3): an array of
 * one-byte items that decodes to exactly the default limit and one that passes it by one item, in
 * `cbor` and `json`, and of `json` strings, plain and escaped. Run with `pnpm run bench`.
 *
 * They run from source under Vite's module runner, which turns every call between the library's
 * modules into an export getter call, so the timings include that overhead (the warning about it is
 * turned off in `vitest.config.mjs`). Use them to compare one branch with another on the same
 * machine, not as absolute timings.
 */
import { test } from "vitest";
import { VALUE_COST } from "../src/budget.js";
import { type CborItem, DataError } from "../src/index.js";
import { type Types } from "../src/generated/index.js";
import { DEFAULT_DATA_LIMITS, decodeData, encodeData } from "../src/wire/index.js";
import { chainedKey, ladderKey, nearDuplicateKeys, residues, treeKey, written } from "../test/support.js";
import { RUN } from "./options.js";

const TYPES: Types = {};

function tagged(tags: number, item: CborItem): CborItem {
  let value = item;
  for (let i = 0; i < tags; i++) value = { kind: "tag", tag: 1n, item: value };
  return value;
}

/**
 * 100 items, each 8 tags around an array that holds 8 tags around an integer: 16 tags on every path,
 * the default limit, the input of the Rust `data/decode/cbor_tags` benchmark.
 */
const TAG_RUNS: CborItem = {
  kind: "array",
  items: Array.from({ length: 100 }, (_, index) =>
    tagged(8, { kind: "array", items: [tagged(8, { kind: "uint", value: BigInt(index) })] }),
  ),
};

const ENCODED = encodeData("any", TYPES, TAG_RUNS, "cbor");

const decoded = decodeData("any", TYPES, ENCODED, "cbor") as CborItem;
if (decoded.kind !== "array" || decoded.items.length !== 100) throw new Error("the tag runs do not decode back");

test("data/decode/cbor_tags", async ({ bench }) => {
  await bench("data/decode/cbor_tags", () => {
    decodeData("any", TYPES, ENCODED, "cbor");
  }).run(RUN);
});

test("data/encode/cbor_tags", async ({ bench }) => {
  await bench("data/encode/cbor_tags", () => {
    encodeData("any", TYPES, TAG_RUNS, "cbor");
  }).run(RUN);
});

const ALLOWED_SIMPLE = [...Array.from({ length: 20 }, (_, n) => n), ...Array.from({ length: 224 }, (_, n) => n + 32)];

/** 100 simple values with a CBOR form of their own (0 to 19 and 32 to 255, cycling) in one array. */
const SIMPLE_RUN: CborItem = {
  kind: "array",
  items: Array.from({ length: 100 }, (_, index) => ({
    kind: "simple",
    value: ALLOWED_SIMPLE[index % ALLOWED_SIMPLE.length] as number,
  })),
};

if (encodeData("any", TYPES, SIMPLE_RUN, "cbor").length !== 182) throw new Error("the simple run does not encode");

test("data/encode/cbor_simple", async ({ bench }) => {
  await bench("data/encode/cbor_simple", () => {
    encodeData("any", TYPES, SIMPLE_RUN, "cbor");
  }).run(RUN);
});

/**
 * One map of 100 entries whose keys take turns as text, an unsigned integer, a byte string and a
 * one-item array, so the duplicate-key check (spec 12.3) meets every kind of key it compares: the
 * input of the Rust `data/decode/cbor_map_any` benchmark.
 */
const MIXED_KEY_MAP: CborItem = {
  kind: "map",
  entries: Array.from({ length: 100 }, (_, index): readonly [CborItem, CborItem] => {
    const n = BigInt(index);
    const bytes = new Uint8Array(8);
    new DataView(bytes.buffer).setBigUint64(0, n);
    const keys: CborItem[] = [
      { kind: "text", value: `field-${String(index).padStart(3, "0")}` },
      { kind: "uint", value: n },
      { kind: "bytes", value: bytes },
      { kind: "array", items: [{ kind: "uint", value: n }] },
    ];
    return [keys[index % 4] as CborItem, { kind: "uint", value: n }];
  }),
};

const MAP_ENCODED = encodeData("any", TYPES, MIXED_KEY_MAP, "cbor");
if (MAP_ENCODED.length !== 766) throw new Error("the mixed-key map is not the Rust benchmark's input");

const mapDecoded = decodeData("any", TYPES, MAP_ENCODED, "cbor") as CborItem;
if (mapDecoded.kind !== "map" || mapDecoded.entries.length !== 100) {
  throw new Error("the mixed-key map does not decode back");
}

test("data/decode/cbor_map_any", async ({ bench }) => {
  await bench("data/decode/cbor_map_any", () => {
    decodeData("any", TYPES, MAP_ENCODED, "cbor");
  }).run(RUN);
});

test("data/encode/cbor_map_any", async ({ bench }) => {
  await bench("data/encode/cbor_map_any", () => {
    encodeData("any", TYPES, MIXED_KEY_MAP, "cbor");
  }).run(RUN);
});

/**
 * 32 maps of 8 entries whose keys are one-entry maps, so the duplicate-key check (spec 12.3)
 * compares every key by its encoded bytes: the input of the Rust `data/decode/cbor_map_keys`
 * benchmark.
 */
const MAP_KEYED_MAPS: CborItem = {
  kind: "array",
  items: Array.from({ length: 32 }, (_, map): CborItem => ({
    kind: "map",
    entries: Array.from({ length: 8 }, (_, entry): readonly [CborItem, CborItem] => [
      { kind: "map", entries: [[{ kind: "text", value: "id" }, { kind: "uint", value: BigInt(map * 8 + entry) }]] },
      { kind: "uint", value: BigInt(entry) },
    ]),
  })),
};

const MAP_KEYS_ENCODED = encodeData("any", TYPES, MAP_KEYED_MAPS, "cbor");
if (MAP_KEYS_ENCODED.length !== 1802) throw new Error("the map-keyed maps are not the Rust benchmark's input");

test("data/decode/cbor_map_keys", async ({ bench }) => {
  await bench("data/decode/cbor_map_keys", () => {
    decodeData("any", TYPES, MAP_KEYS_ENCODED, "cbor");
  }).run(RUN);
});

/** The Rust `order` value: one map of six text keys. */
function order(index: number): CborItem {
  const n = BigInt(index);
  const text = (value: string): CborItem => ({ kind: "text", value });
  return {
    kind: "map",
    entries: [
      [text("id"), { kind: "uint", value: n }],
      [text("sku"), text(`SKU-${String(index).padStart(5, "0")}`)],
      [text("price"), { kind: "float", value: index * 1.25 }],
      [text("delta"), { kind: "nint", value: n }],
      [text("paid"), { kind: "bool", value: index % 2 === 0 }],
      [text("note"), { kind: "null" }],
    ],
  };
}

/** A page of 100 orders, the input of the Rust `data/decode/cbor` and `data/encode/cbor` benchmarks: 101 small maps. */
const ORDERS: CborItem = {
  kind: "map",
  entries: [
    [{ kind: "text", value: "page" }, { kind: "uint", value: 1n }],
    [{ kind: "text", value: "items" }, { kind: "array", items: Array.from({ length: 100 }, (_, i) => order(i)) }],
  ],
};

const ORDERS_ENCODED = encodeData("any", TYPES, ORDERS, "cbor");

test("data/decode/cbor_orders", async ({ bench }) => {
  await bench("data/decode/cbor_orders", () => {
    decodeData("any", TYPES, ORDERS_ENCODED, "cbor");
  }).run(RUN);
});

test("data/encode/cbor_orders", async ({ bench }) => {
  await bench("data/encode/cbor_orders", () => {
    encodeData("any", TYPES, ORDERS, "cbor");
  }).run(RUN);
});

/** The head of an array of `length` items, below 65536. */
function arrayHead(length: number): number[] {
  if (length < 24) return [0x80 | length];
  if (length < 256) return [0x98, length];
  return [0x99, length >> 8, length & 0xff];
}

/** `item` in CBOR with every map of an indefinite length, and arrays and leaves as the encoder writes them. */
function withIndefiniteMaps(item: CborItem): number[] {
  switch (item.kind) {
    case "map":
      return [0xbf, ...item.entries.flatMap((entry) => entry.flatMap(withIndefiniteMaps)), 0xff];
    case "array":
      return [...arrayHead(item.items.length), ...item.items.flatMap(withIndefiniteMaps)];
    default:
      return [...encodeData("any", TYPES, item, "cbor")];
  }
}

/**
 * Maps of an indefinite length, which the decoder reads apart from definite ones (spec 12.3): the
 * page of orders with its 101 maps indefinite, all keyed by text, and the input of
 * `data/decode/cbor_map_keys` with its 288 maps indefinite, 32 of them keyed by maps that the
 * duplicate-key check hashes. Each map of fewer than 24 entries takes one byte more than its
 * definite form, so the length shows that every map is indefinite.
 */
const INDEFINITE_SHAPES: readonly {
  readonly name: string;
  readonly value: CborItem;
  readonly maps: number;
  readonly length: number;
  readonly compositeKeys: boolean;
}[] = [
  { name: "map_indefinite", value: ORDERS, maps: 101, length: 4968, compositeKeys: false },
  { name: "key_indefinite", value: MAP_KEYED_MAPS, maps: 288, length: 2090, compositeKeys: true },
];

for (const { name, value, maps, length, compositeKeys } of INDEFINITE_SHAPES) {
  const encoded = Uint8Array.from(withIndefiniteMaps(value));
  const definite = encodeData("any", TYPES, value, "cbor");
  if (encoded.length !== length || encoded.length !== definite.length + maps) {
    throw new Error(`cbor_${name} is not ${length} bytes with ${maps} indefinite maps`);
  }
  const back = decodeData("any", TYPES, encoded, "cbor") as CborItem;
  const outer = back.kind === "array" ? back.items[0] : back;
  if (outer?.kind !== "map" || outer.entries.some(([key]) => key.kind === "map") !== compositeKeys) {
    const keys = compositeKeys ? "with" : "without";
    throw new Error(`cbor_${name} does not hold an indefinite map ${keys} composite keys`);
  }
  const reencoded = encodeData("any", TYPES, back, "cbor");
  if (reencoded.length !== definite.length || reencoded.some((b, i) => b !== definite[i])) {
    throw new Error(`cbor_${name} does not decode back`);
  }

  test(`data/decode/cbor_${name}`, async ({ bench }) => {
    await bench(`data/decode/cbor_${name}`, () => {
      decodeData("any", TYPES, encoded, "cbor");
    }).run(RUN);
  });
}

/** The page of orders as contract types: a struct of a `u32` and a list of six-field structs. */
const ORDER_TYPES: Types = {
  Order: {
    struct: {
      fields: [
        { name: "id", type: "u64" },
        { name: "sku", type: "string" },
        { name: "price", type: "f64" },
        { name: "delta", type: "i64" },
        { name: "paid", type: "bool" },
        { name: "note", type: { option: "string" } },
      ],
    },
  },
  Page: {
    struct: {
      fields: [
        { name: "page", type: "u32" },
        { name: "items", type: { list: { ref: "Order" } } },
      ],
    },
  },
};

const typedPage = decodeData({ ref: "Page" }, ORDER_TYPES, ORDERS_ENCODED, "cbor") as { items: unknown[] };
if (typedPage.items.length !== 100) throw new Error("the orders do not decode as a typed page");

test("data/decode/cbor_orders_typed", async ({ bench }) => {
  await bench("data/decode/cbor_orders_typed", () => {
    decodeData({ ref: "Page" }, ORDER_TYPES, ORDERS_ENCODED, "cbor");
  }).run(RUN);
});

/** An array of `count` {@link residues}. */
function arrayOf(count: number): CborItem {
  return { kind: "array", items: residues(count) };
}

/**
 * The shapes that make a duplicate-key check (spec 12.3) walk large keys, the inputs of the Rust
 * `data/{decode,encode}/cbor_key_{chain,large,near_duplicates}` benchmarks: 15 maps nested as keys
 * around an array of 65536 integers (depth 16, the default limit), one map keyed by that array, and
 * one map of 16 keys of 4096 integers each that differ only in their last item. Then the shapes
 * that put maps keyed by maps at every level of a key, the inputs of
 * `data/{decode,encode}/cbor_key_ladder`, `data/decode/cbor_key_tree` and
 * `data/decode/cbor_key_ladder_127`: 15 ladder maps around an array of 65356 integers, a tree of
 * maps keyed by maps 13 levels deep, and 126 ladder maps around an array of 63844 integers, read
 * with a depth limit of 127. Encoders stop at 16 (spec 12.3), so that last shape is written by
 * {@link written}.
 */
const KEY_SHAPES: readonly {
  readonly name: string;
  readonly value: CborItem;
  readonly length: number;
  readonly maxDepth: number;
  readonly encodes: boolean;
}[] = [
  { name: "chain", value: chainedKey(15, arrayOf(65_536)), length: 65_571, maxDepth: 16, encodes: true },
  { name: "large", value: chainedKey(1, arrayOf(65_536)), length: 65_543, maxDepth: 16, encodes: true },
  { name: "near_duplicates", value: nearDuplicateKeys(16, 4096), length: 65_601, maxDepth: 16, encodes: true },
  { name: "ladder", value: ladderKey(15, arrayOf(65_356), 3), length: 65_569, maxDepth: 16, encodes: true },
  { name: "tree", value: treeKey(13), length: 57_061, maxDepth: 16, encodes: false },
  {
    name: "ladder_127",
    value: ladderKey(126, arrayOf(65_356 - 126 * 12), 3),
    length: 65_917,
    maxDepth: 127,
    encodes: false,
  },
];

for (const { name, value, length, maxDepth, encodes } of KEY_SHAPES) {
  const limits = { ...DEFAULT_DATA_LIMITS, maxDepth };
  const write = (item: CborItem): Uint8Array =>
    maxDepth > DEFAULT_DATA_LIMITS.maxDepth ? written(item) : encodeData("any", TYPES, item, "cbor");
  const encoded = write(value);
  if (encoded.length !== length) throw new Error(`cbor_key_${name} is not the Rust benchmark's input`);
  if (written(value).some((b, i) => b !== encoded[i])) throw new Error(`cbor_key_${name} is not written as encoded`);
  const decodedShape = decodeData("any", TYPES, encoded, "cbor", limits) as CborItem;
  const back = write(decodedShape);
  if (back.some((b, i) => b !== encoded[i])) throw new Error(`cbor_key_${name} does not decode back`);

  test(`data/decode/cbor_key_${name}`, async ({ bench }) => {
    await bench(`data/decode/cbor_key_${name}`, () => {
      decodeData("any", TYPES, encoded, "cbor", limits);
    }).run(RUN);
  });

  if (encodes) {
    test(`data/encode/cbor_key_${name}`, async ({ bench }) => {
      await bench(`data/encode/cbor_key_${name}`, () => {
        encodeData("any", TYPES, value, "cbor");
      }).run(RUN);
    });
  }
}

/**
 * The items of an array of one-byte zeros that, with the array's own value, cost exactly the default
 * decoded-size limit: 262,143 at 8 MiB. These decoders charge each value its protocol unit and
 * nothing for the room an array reserves, so this count fits in both codecs; the Rust
 * `data/decode/{cbor,json}_budget` benchmarks of the same shape hold 131,072, since `pavia-proto`
 * also charges the slots an array doubles into (spec 12.3 lets a receiver charge them).
 */
const BUDGET_ITEMS = DEFAULT_DATA_LIMITS.maxDecoded / VALUE_COST - 1;

/** An indefinite-length cbor array of `count` zeros, so that each item is counted as it is read. */
function indefiniteZeros(count: number): Uint8Array {
  const bytes = new Uint8Array(count + 2);
  bytes[0] = 0x9f;
  bytes[bytes.length - 1] = 0xff;
  return bytes;
}

/** A json array of `count` zeros. */
function jsonZeros(count: number): Uint8Array {
  return new TextEncoder().encode(`[${Array.from({ length: count }, () => "0").join(",")}]`);
}

const BUDGET_CASES = [
  { codec: "cbor", within: indefiniteZeros(BUDGET_ITEMS), past: indefiniteZeros(BUDGET_ITEMS + 1) },
  { codec: "json", within: jsonZeros(BUDGET_ITEMS), past: jsonZeros(BUDGET_ITEMS + 1) },
] as const;

for (const { codec, within, past } of BUDGET_CASES) {
  test(`data/decode/${codec}_budget`, async ({ bench }) => {
    let decodedWithin: unknown;
    await bench(`data/decode/${codec}_budget`, () => {
      decodedWithin = decodeData("any", TYPES, within, codec);
    }).run(RUN);
    const array = decodedWithin as CborItem & { kind: "array" };
    if (array.kind !== "array" || array.items.length !== BUDGET_ITEMS) {
      throw new Error(`${codec}_budget did not decode its ${BUDGET_ITEMS} items`);
    }
  });

  test(`data/decode/${codec}_past_budget`, async ({ bench }) => {
    let refused: unknown;
    await bench(`data/decode/${codec}_past_budget`, () => {
      try {
        decodeData("any", TYPES, past, codec);
      } catch (error) {
        refused = error;
      }
    }).run(RUN);
    if (!(refused instanceof DataError) || refused.reason !== "over_budget") {
      throw new Error(`${codec}_past_budget was not refused as over_budget`);
    }
  });
}

/**
 * A json object of 100 distinct keys, past the 16 the repeat check compares in place, so the decode
 * sorts a record for each: the input of the Rust `data/decode/json_keys_sorted` benchmark.
 */
const SORTED_KEYS = new TextEncoder().encode(
  `{${Array.from({ length: 100 }, (_, key) => `"key${String(key).padStart(3, "0")}":${key}`).join(",")}}`,
);

test("data/decode/json_keys_sorted", async ({ bench }) => {
  let object: unknown;
  await bench("data/decode/json_keys_sorted", () => {
    object = decodeData("any", TYPES, SORTED_KEYS, "json");
  }).run(RUN);
  const decodedObject = object as { kind: string; entries?: readonly unknown[] };
  if (decodedObject.kind !== "map" || decodedObject.entries?.length !== 100) {
    throw new Error("json_keys_sorted did not decode its 100 keys as a map");
  }
});

/**
 * A json array of 100 strings of 1000 characters, each charged by its UTF-8 length before its text is
 * built: plain text, and text with an escape every 10 characters.
 */
const STRING_CASES = [
  { name: "plain", piece: "abcdefghij", text: "abcdefghij" },
  { name: "escaped", piece: String.raw`abcdefgh\n`, text: "abcdefgh\n" },
] as const;

for (const { name, piece, text } of STRING_CASES) {
  const input = new TextEncoder().encode(`[${Array.from({ length: 100 }, () => `"${piece.repeat(100)}"`).join(",")}]`);
  test(`data/decode/json_strings_${name}`, async ({ bench }) => {
    let array: unknown;
    await bench(`data/decode/json_strings_${name}`, () => {
      array = decodeData("any", TYPES, input, "json");
    }).run(RUN);
    const items = (array as { kind: string; items?: readonly { kind: string; value?: unknown }[] }).items ?? [];
    if (items.length !== 100 || items.some((item) => item.value !== text.repeat(100))) {
      throw new Error(`json_strings_${name} did not decode its 100 strings`);
    }
  });
}
