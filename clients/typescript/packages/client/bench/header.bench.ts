/**
 * Benchmark of the header decoder's duplicate-key check (spec 5.4.1, 12.3), run with
 * `pnpm run bench`: the header of the Rust `session/hello_map_keys` benchmark, a HELLO header with
 * an unknown key whose value is a map of 8 entries keyed by one-entry maps, so every one of those
 * keys compares by the bytes a data section writes for it.
 *
 * It runs from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use it to compare one branch with another on the same machine.
 */
import { test } from "vitest";
import { decodeHeader } from "../src/index.js";
import { hexToBytes, protocolError } from "../test/support.js";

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
  }).run();
});
