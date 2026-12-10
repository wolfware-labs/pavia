import { describe, expect, it } from "vitest";
import { decodedBudget, decodedFloor, VALUE_COST } from "../src/budget.js";
import { type CborItem, decodeCborItem } from "../src/cbor.js";
import {
  ClientSession,
  DEFAULT_DATA_LIMITS,
  DEFAULT_MAX_FRAME,
  type Codec,
  decodeData,
  encodeData,
  MAX_FRAME_FLOOR,
} from "../src/index.js";
import { type JsonValue, parseJson } from "../src/json.js";
import { dataError, encodeError, hexToBytes } from "./support.js";

const TEXT = new TextEncoder();
const DEPTH = 16;

function fail(reason: string): Error {
  return new Error(reason);
}

function cbor(hex: string, maxDecoded: number): unknown {
  return decodeCborItem(hexToBytes(hex), DEPTH, maxDecoded, fail);
}

function json(text: string, maxDecoded: number): unknown {
  return parseJson(TEXT.encode(text), DEPTH, maxDecoded, fail);
}

const CBOR_COSTS: readonly (readonly [string, string, number])[] = [
  ["null", "f6", 32],
  ["a float", "fb 3ff0000000000000", 32],
  ["an array of null", "81 f6", 64],
  ["an empty array", "80", 32],
  ["a 3-byte text", "63 616263", 35],
  ["a 3-byte byte string", "43 010203", 35],
  ["an empty text", "60", 32],
  ["an indefinite text of two chunks", "7f 61 61 61 62 ff", 34],
  ["an indefinite byte string of two chunks", "5f 41 01 42 0203 ff", 35],
  ["an indefinite array of two nulls", "9f f6 f6 ff", 96],
  ["a map of one text key and null", "a1 61 61 f6", 97],
  ["an indefinite map of one text key and null", "bf 61 61 f6 ff", 97],
  ["a tag around a 0", "c1 00", 64],
  ["two tags around a 0", "c1 c2 00", 96],
  ["a map in a map key", "a1 a1 01 02 03", 160],
  ["a text and an array in a map key", "a1 82 61 61 80 f6", 32 + 32 + 33 + 32 + 32],
];

const JSON_COSTS: readonly (readonly [string, string, number])[] = [
  ["null", "null", 32],
  ["a number", "1.5", 32],
  ["an array of null", "[null]", 64],
  ["an empty array", "[]", 32],
  ["a 3-byte text", '"abc"', 35],
  ["a text of two 2-byte characters", '"éé"', 36],
  ["a text of one 3-byte character", '"\\u20ac"', 35],
  ["a text of one 4-byte character", '"\\ud83d\\ude00"', 36],
  ["an object of one key and null", '{"a":null}', 97],
  ["an object of a 3-byte key", '{"abc":true}', 32 + 35 + 32],
  ["an empty object", "{}", 32],
];

describe("the cost model of the cbor decoder", () => {
  for (const [name, hex, cost] of CBOR_COSTS) {
    it(`prices ${name} at ${cost} bytes: taken at exactly that, refused one byte below`, () => {
      expect(() => cbor(hex, cost)).not.toThrow();
      expect(() => cbor(hex, cost - 1)).toThrow("over_budget");
    });
  }

  it("prices [null] at one value for the array and one for the element, and a 3-byte text at 32 + 3", () => {
    expect(VALUE_COST).toBe(32);
    expect(() => cbor("81 f6", VALUE_COST * 2)).not.toThrow();
    expect(() => cbor("63 616263", VALUE_COST + 3)).not.toThrow();
  });

  it("counts a value of any kind, the simple values and floats included, at the same price", () => {
    for (const hex of ["f4", "f5", "f7", "f0", "f8 20", "f9 3c00", "fa 3f800000", "00", "20", "1b ffffffffffffffff"]) {
      expect(() => cbor(hex, VALUE_COST), hex).not.toThrow();
      expect(() => cbor(hex, VALUE_COST - 1), hex).toThrow("over_budget");
    }
  });
});

describe("the cost model of the json decoder", () => {
  for (const [name, text, cost] of JSON_COSTS) {
    it(`prices ${name} at ${cost} bytes: taken at exactly that, refused one byte below`, () => {
      expect(() => json(text, cost)).not.toThrow();
      expect(() => json(text, cost - 1)).toThrow("over_budget");
    });
  }
});

const RUST_CBOR_CASES = [
  "f6",
  "f5",
  "18 ff",
  "20",
  "f9 3e 00",
  "f8 20",
  "64 74 65 78 74",
  "7f 62 61 62 62 63 63 ff",
  "42 01 02",
  "5f 41 01 42 02 03 ff",
  "82 01 82 02 63 61 62 63",
  "9f 01 02 ff",
  "a2 61 61 01 61 62 02",
  "bf 61 61 01 ff",
  "a1 61 61 a1 62 62 62 01",
  "c1 c2 63 61 62 63",
  "81 c1 18 2a",
  "a1 82 01 02 63 61 62 63",
  "a2 82 01 02 01 83 01 02 03 02",
  "a1 a1 01 02 03",
  "a2 01 02 a1 01 02 03",
  "a1 c1 61 61 01",
  "a2 61 61 01 82 01 02 02",
  "bf 82 01 02 01 ff",
  "a2 f6 01 f5 02",
];

const RUST_JSON_CASES = [
  "null",
  "true",
  "255",
  "-1",
  "1.5",
  '"text"',
  '"a\\nb"',
  '[1,[2,"abc"]]',
  '{"a":1,"bc":[2,3]}',
  '{"a":{"b":"c"}}',
  "[]",
  "{}",
];

function costOfCbor(item: CborItem): number {
  switch (item.kind) {
    case "text":
      return VALUE_COST + TEXT.encode(item.value).length;
    case "bytes":
      return VALUE_COST + item.value.length;
    case "array":
      return VALUE_COST + item.items.reduce((sum, element) => sum + costOfCbor(element), 0);
    case "map":
      return VALUE_COST + item.entries.reduce((sum, [key, value]) => sum + costOfCbor(key) + costOfCbor(value), 0);
    case "tag":
      return VALUE_COST + costOfCbor(item.item);
    default:
      return VALUE_COST;
  }
}

function costOfJson(value: JsonValue): number {
  switch (value.kind) {
    case "string":
      return VALUE_COST + TEXT.encode(value.value).length;
    case "array":
      return VALUE_COST + value.items.reduce((sum, element) => sum + costOfJson(element), 0);
    case "object":
      return (
        VALUE_COST +
        value.entries.reduce(
          (sum, [key, element]) => sum + VALUE_COST + TEXT.encode(key).length + costOfJson(element),
          0,
        )
      );
    default:
      return VALUE_COST;
  }
}

describe("the cost of the cases pavia-proto prices", () => {
  for (const hex of RUST_CBOR_CASES) {
    it(`takes cbor ${hex} at its cost and refuses it one byte below`, () => {
      const cost = costOfCbor(decodeCborItem(hexToBytes(hex), DEPTH, Number.MAX_SAFE_INTEGER, fail));
      expect(() => cbor(hex, cost)).not.toThrow();
      expect(() => cbor(hex, cost - 1)).toThrow("over_budget");
    });
  }

  for (const text of RUST_JSON_CASES) {
    it(`takes json ${text} at its cost and refuses it one byte below`, () => {
      const cost = costOfJson(parseJson(TEXT.encode(text), DEPTH, Number.MAX_SAFE_INTEGER, fail));
      expect(() => json(text, cost)).not.toThrow();
      expect(() => json(text, cost - 1)).toThrow("over_budget");
    });
  }

  it("prices the cbor cases at the figures the Rust tests count", () => {
    const costs = RUST_CBOR_CASES.slice(0, 8).map((hex) =>
      costOfCbor(decodeCborItem(hexToBytes(hex), DEPTH, Number.MAX_SAFE_INTEGER, fail)),
    );
    expect(costs).toEqual([32, 32, 32, 32, 32, 32, 36, 36]);
  });
});

describe("a decoded size past the limit", () => {
  it("refuses a definite array of one-byte elements, whatever its encoded size", () => {
    const elements = 4000;
    const bytes = hexToBytes(`99 ${elements.toString(16).padStart(4, "0")} ${"00".repeat(elements)}`);
    const cost = VALUE_COST * (elements + 1);
    expect(() => decodeCborItem(bytes, DEPTH, cost, fail)).not.toThrow();
    expect(() => decodeCborItem(bytes, DEPTH, cost - 1, fail)).toThrow("over_budget");
    expect(() => decodeCborItem(bytes, DEPTH, bytes.length, fail)).toThrow("over_budget");
  });

  it("refuses an indefinite array, a definite map and an indefinite map of one-byte elements", () => {
    const count = 4000;
    const budget = VALUE_COST * count;
    const entry = (index: number): string => `19 ${index.toString(16).padStart(4, "0")} 00`;
    const entries = Array.from({ length: count }, (_, index) => entry(index)).join(" ");
    const indefinite = hexToBytes(`9f ${"00".repeat(count)} ff`);
    const definiteMap = hexToBytes(`b9 ${count.toString(16).padStart(4, "0")} ${entries}`);
    const indefiniteMap = hexToBytes(`bf ${entries} ff`);
    for (const bytes of [indefinite, definiteMap, indefiniteMap]) {
      expect(() => decodeCborItem(bytes, DEPTH, budget, fail)).toThrow("over_budget");
    }
    const total = VALUE_COST * (1 + 2 * count);
    expect(() => decodeCborItem(indefiniteMap, DEPTH, total, fail)).not.toThrow();
    expect(() => decodeCborItem(indefiniteMap, DEPTH, total - 1, fail)).toThrow("over_budget");
  });

  it("refuses a definite array at its header, before it reads an element", () => {
    const elements = 1000;
    const body = `${"00".repeat(500)}1c${"00".repeat(elements - 501)}`;
    const bytes = hexToBytes(`99 ${elements.toString(16).padStart(4, "0")} ${body}`);
    expect(() => decodeCborItem(bytes, DEPTH, 20_000, fail)).toThrow("over_budget");
    expect(() => decodeCborItem(bytes, DEPTH, 1_000_000, fail)).toThrow("malformed");
  });

  it("refuses a definite map at its header, two values to an entry", () => {
    const entries = 1000;
    const body = `${"0000".repeat(entries - 1)}1c00`;
    const bytes = hexToBytes(`b9 ${entries.toString(16).padStart(4, "0")} ${body}`);
    expect(() => decodeCborItem(bytes, DEPTH, 2 * VALUE_COST * entries, fail)).toThrow("over_budget");
    expect(() => decodeCborItem(bytes, DEPTH, 2 * VALUE_COST * entries + VALUE_COST, fail)).toThrow("malformed");
  });

  it("answers a declared length the bytes cannot hold malformed, as it did before the limit", () => {
    for (const hex of ["9b 00ffffffffffffff 00", "99 03e8 00 00", "9b ffffffffffffffff", "b9 0002 00 00 00"]) {
      expect(() => cbor(hex, VALUE_COST), hex).toThrow("malformed");
    }
  });

  it("refuses a long text or byte string by its length before it is copied", () => {
    for (const head of ["79", "59"]) {
      const bytes = hexToBytes(`${head} 4000 ${"61".repeat(0x4000)}`);
      expect(() => decodeCborItem(bytes, DEPTH, VALUE_COST + 0x4000, fail), head).not.toThrow();
      expect(() => decodeCborItem(bytes, DEPTH, VALUE_COST + 0x3fff, fail), head).toThrow("over_budget");
    }
  });

  it("refuses an array of one-byte elements in json", () => {
    const count = 4000;
    const text = `[${Array.from({ length: count }, () => "0").join(",")}]`;
    expect(() => json(text, VALUE_COST * (count + 1))).not.toThrow();
    expect(() => json(text, VALUE_COST * (count + 1) - 1)).toThrow("over_budget");
  });

  it("refuses an object with many keys in json, each key a value of its own", () => {
    const count = 500;
    const text = `{${Array.from({ length: count }, (_, i) => `"k${String(i).padStart(3, "0")}":0`).join(",")}}`;
    const cost = VALUE_COST + count * (VALUE_COST + 4 + VALUE_COST);
    expect(() => json(text, cost)).not.toThrow();
    expect(() => json(text, cost - 1)).toThrow("over_budget");
  });

  it("reports over_budget as the DataError reason, in both codecs, and counts before the types apply", () => {
    const limits = { ...DEFAULT_DATA_LIMITS, maxDecoded: 3 * VALUE_COST };
    for (const codec of ["cbor", "json"] as Codec[]) {
      const bytes = encodeData({ list: "u8" }, {}, [1, 2], codec);
      expect(decodeData({ list: "u8" }, {}, bytes, codec, limits)).toEqual([1, 2]);
      const three = encodeData({ list: "u8" }, {}, [1, 2, 3], codec);
      const refused = dataError(() => decodeData({ list: "u8" }, {}, three, codec, limits));
      expect([refused.codec, refused.reason]).toEqual([codec, "over_budget"]);
      const wrong = encodeData({ list: "string" }, {}, ["a", "b", "c"], codec);
      expect(dataError(() => decodeData({ list: "u8" }, {}, wrong, codec, limits)).reason).toBe("over_budget");
    }
  });

  it("checks the limit is a non-negative integer", () => {
    for (const bad of [Number.NaN, -1, 1.5, Number.POSITIVE_INFINITY]) {
      expect(() => decodeData("u8", {}, Uint8Array.of(1), "cbor", { ...DEFAULT_DATA_LIMITS, maxDecoded: bad })).toThrow(
        RangeError,
      );
      expect(() => decodeData("u8", {}, TEXT.encode("1"), "json", { ...DEFAULT_DATA_LIMITS, maxDecoded: bad })).toThrow(
        RangeError,
      );
    }
  });
});

describe("the decoded-size limit of a session", () => {
  it("defaults to 8 frames of the default max_frame, here and in DEFAULT_DATA_LIMITS", () => {
    expect(DEFAULT_DATA_LIMITS.maxDecoded).toBe(8 * DEFAULT_MAX_FRAME);
    expect(new ClientSession({}, 0).maxDecoded).toBe(8_388_608);
  });

  it("follows the max_frame the client advertises", () => {
    expect(new ClientSession({ limits: { maxFrame: 2_097_152n } }, 0).maxDecoded).toBe(16_777_216);
    const floor = new ClientSession({ limits: { maxFrame: BigInt(MAX_FRAME_FLOOR) } }, 0);
    expect(floor.maxDecoded).toBe(8 * MAX_FRAME_FLOOR);
  });

  it("takes a value set, as it is", () => {
    expect(new ClientSession({ maxDecoded: 1_048_607 }, 0).maxDecoded).toBe(1_048_607);
    expect(new ClientSession({ maxDecoded: 100_000_000 }, 0).maxDecoded).toBe(100_000_000);
  });

  it("refuses a value below one text string of max_frame less one byte, at each max_frame", () => {
    for (const maxFrame of [MAX_FRAME_FLOOR, 1_048_576, 4_194_304]) {
      const floor = VALUE_COST + maxFrame - 1;
      expect(decodedFloor(maxFrame)).toBe(floor);
      const limits = { maxFrame: BigInt(maxFrame) };
      expect(new ClientSession({ limits, maxDecoded: floor }, 0).maxDecoded).toBe(floor);
      const below = () => new ClientSession({ limits, maxDecoded: floor - 1 }, 0);
      expect(encodeError(below).kind).toBe("limits_below_floor");
    }
    expect([decodedFloor(MAX_FRAME_FLOOR), decodedFloor(DEFAULT_MAX_FRAME)]).toEqual([65_567, 1_048_607]);
    expect(decodedBudget(DEFAULT_MAX_FRAME)).toBe(8_388_608);
  });

  it("accepts a text string of max_frame less one byte at the floor", () => {
    const text = "a".repeat(MAX_FRAME_FLOOR - 1);
    const floor = decodedFloor(MAX_FRAME_FLOOR);
    const limits = { ...DEFAULT_DATA_LIMITS, maxDecoded: floor };
    for (const codec of ["cbor", "json"] as Codec[]) {
      const bytes = encodeData("string", {}, text, codec);
      expect(decodeData("string", {}, bytes, codec, limits)).toBe(text);
    }
  });

  it("refuses a limit that is not a non-negative integer with a RangeError", () => {
    for (const bad of [Number.NaN, 1.5, Number.POSITIVE_INFINITY, -1]) {
      expect(() => new ClientSession({ maxDecoded: bad }, 0), String(bad)).toThrow(RangeError);
    }
  });
});
