/**
 * Benchmarks of the data codec's tag-path rule and simple-value check (spec 12.3), run with
 * `pnpm run bench`.
 *
 * They run from source under Vite's module runner, which turns every call between the library's
 * modules into an export getter call, so the timings include that overhead (the warning about it is
 * turned off in `vitest.config.mjs`). Use them to compare one branch with another on the same
 * machine, not as absolute timings.
 */
import { test } from "vitest";
import { type CborItem, decodeData, encodeData, type Types } from "../src/index.js";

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
  }).run();
});

test("data/encode/cbor_tags", async ({ bench }) => {
  await bench("data/encode/cbor_tags", () => {
    encodeData("any", TYPES, TAG_RUNS, "cbor");
  }).run();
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
  }).run();
});
