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
