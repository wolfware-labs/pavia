/**
 * Benchmarks of the header decoder's duplicate-key check (spec 5.4.1, 12.3), run with
 * `pnpm run bench`: the header of the Rust `session/hello_map_keys` benchmark, a HELLO header with
 * an unknown key whose value is a map of 8 entries keyed by one-entry maps, so every one of those
 * keys compares by the bytes a data section writes for it, and the headers of the Rust
 * `session/hello_key_{near_duplicates,chain,ladder}` benchmarks, whose unknown key holds 16
 * near-duplicate array keys, a chain of maps nested as keys or a ladder of them that fills the header.
 *
 * It runs from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use it to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import { type CborItem } from "../src/index.js";
import { DEFAULT_HEADER_LIMITS, decodeHeader, encodeData } from "../src/wire/index.js";
import {
  chainedKey,
  concat,
  hexToBytes,
  ladderKey,
  nearDuplicateKeys,
  protocolError,
  residues,
} from "../test/support.js";
import { RUN } from "./options.js";

const HELLO_MAP_KEYS = hexToBytes(
  "a4 0e 81 01 10 81 64 63 62 6f 72 12 81 65 63 61 6c 6c 73 18 63 a8 " +
    "a1 62 69 64 00 00 a1 62 69 64 01 01 a1 62 69 64 02 02 a1 62 69 64 03 03 " +
    "a1 62 69 64 04 04 a1 62 69 64 05 05 a1 62 69 64 06 06 a1 62 69 64 07 07",
);

if (decodeHeader(HELLO_MAP_KEYS)?.length !== 4) throw new Error("the HELLO header does not decode to 4 entries");
const REPEATED = HELLO_MAP_KEYS.slice();
REPEATED[REPEATED.length - 2] = 0x06;
if (protocolError(() => decodeHeader(REPEATED)).reason !== "duplicate_key") {
  throw new Error("the header decoder does not compare the keys under key 99");
}

test("header/decode/map_keys", async ({ bench }) => {
  await bench("header/decode/map_keys", () => {
    decodeHeader(HELLO_MAP_KEYS);
  }).run(RUN);
});

const HELLO_THREE_KEYS = "a4 0e 81 01 10 81 64 63 62 6f 72 12 81 65 63 61 6c 6c 73";

/**
 * The header of the minimal WebSocket HELLO with one more key, 99, whose value is `value`, which the
 * session ignores (spec 5.4.1).
 */
function headerWithKey99(value: CborItem): Uint8Array {
  return concat([hexToBytes(`${HELLO_THREE_KEYS} 18 63`), encodeData("any", {}, value, "cbor")]);
}

/** `shape` around an array of integers just long enough for the header to fill its limit. */
function filling(shape: (inner: CborItem) => CborItem): CborItem {
  const unfilled = headerWithKey99(shape({ kind: "array", items: residues(256) })).length - 256;
  return shape({ kind: "array", items: residues(DEFAULT_HEADER_LIMITS.maxSize - unfilled) });
}

const nearDuplicates = nearDuplicateKeys(16, 960);
const ladder = filling((inner) => ladderKey(14, inner, 3));
const HEADER_KEY_SHAPES: readonly {
  readonly name: string;
  readonly value: CborItem;
  readonly length: number;
  readonly probe: CborItem;
  readonly fromEnd: number;
}[] = [
  { name: "near_duplicates", value: nearDuplicates, length: 15_446, probe: nearDuplicates, fromEnd: 2 },
  {
    name: "chain",
    value: filling((inner) => chainedKey(14, inner)),
    length: DEFAULT_HEADER_LIMITS.maxSize,
    probe: chainedKey(13, nearDuplicateKeys(2, 8000)),
    fromEnd: 15,
  },
  { name: "ladder", value: ladder, length: DEFAULT_HEADER_LIMITS.maxSize, probe: ladder, fromEnd: 2 },
];

for (const { name, value, length, probe, fromEnd } of HEADER_KEY_SHAPES) {
  const header = headerWithKey99(value);
  if (header.length !== length) throw new Error(`${name}: the header is ${header.length} bytes, not ${length}`);
  if (decodeHeader(header)?.length !== 4) throw new Error(`${name}: the header does not decode to 4 entries`);
  const repeated = headerWithKey99(probe);
  if (decodeHeader(repeated)?.length !== 4) throw new Error(`${name}: the probe does not decode to 4 entries`);
  repeated[repeated.length - fromEnd] = (repeated[repeated.length - fromEnd] as number) - 1;
  if (protocolError(() => decodeHeader(repeated)).reason !== "duplicate_key") {
    throw new Error(`${name}: the header decoder does not compare the keys under key 99`);
  }

  test(`header/decode/key_${name}`, async ({ bench }) => {
    await bench(`header/decode/key_${name}`, () => {
      decodeHeader(header);
    }).run(RUN);
  });
}
