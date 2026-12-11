import { keyRecords, PAIRWISE_KEYS, VALUE_COST } from "./budget.js";
import { EncodeError } from "./errors.js";
import { refuseLoneSurrogate, textOfUtf8, utf8Length } from "./utf8.js";

/**
 * One JSON value as read from a data section (spec 12.3). A number keeps its text, so the typed
 * layer can tell `1`, `1.0` and `1e0` apart and read integers past 2^53 exactly.
 */
export type JsonValue =
  | { readonly kind: "null" }
  | { readonly kind: "bool"; readonly value: boolean }
  | { readonly kind: "number"; readonly text: string }
  | { readonly kind: "string"; readonly value: string }
  | { readonly kind: "array"; readonly items: readonly JsonValue[] }
  | { readonly kind: "object"; readonly entries: readonly (readonly [string, JsonValue])[] };

/** Why a JSON data section was refused. */
export type JsonErrorReason = "malformed" | "too_deep" | "duplicate_key" | "over_budget";

const NUMBER = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;

/**
 * Parses `bytes` as one JSON text (RFC 8259) in UTF-8, refusing invalid UTF-8, a byte order mark,
 * NaN and Infinity, duplicate object keys, lone surrogate escapes and nesting deeper than
 * `maxDepth`, where a top-level array or object has depth 1. The values it builds cost, in all,
 * at most `maxDecoded`, counted as it reads: each value, an object key included, costs
 * {@link VALUE_COST} and the UTF-8 length of its text, and the first value that would pass
 * `maxDecoded` is refused as `over_budget`, before it is built (spec 12.3).
 *
 * @throws the error `fail` returns for the first rule that fails.
 */
export function parseJson(
  bytes: Uint8Array,
  maxDepth: number,
  maxDecoded: number,
  fail: (reason: JsonErrorReason) => Error,
): JsonValue {
  const text = textOfUtf8(bytes);
  if (text === undefined) throw fail("malformed");
  const parser = new Parser(text, maxDepth, maxDecoded, fail);
  parser.space();
  const value = parser.value(0);
  parser.space();
  if (parser.pos < text.length) throw fail("malformed");
  return value;
}

class Parser {
  pos = 0;

  constructor(
    private readonly text: string,
    private readonly maxDepth: number,
    private remaining: number,
    private readonly fail: (reason: JsonErrorReason) => Error,
  ) {}

  /** Spends `bytes` of what the value may still decode to, refusing when they are more than is left. */
  private charge(bytes: number): void {
    this.remaining -= bytes;
    if (this.remaining < 0) throw this.fail("over_budget");
  }

  space(): void {
    for (;;) {
      const c = this.text.charCodeAt(this.pos);
      if (c !== 0x20 && c !== 0x09 && c !== 0x0a && c !== 0x0d) return;
      this.pos++;
    }
  }

  value(depth: number): JsonValue {
    const c = this.text[this.pos];
    switch (c) {
      case "{":
        return this.object(this.deeper(depth));
      case "[":
        return this.array(this.deeper(depth));
      case '"':
        return { kind: "string", value: this.valueText() };
      case "t":
        return this.literal("true", { kind: "bool", value: true });
      case "f":
        return this.literal("false", { kind: "bool", value: false });
      case "n":
        return this.literal("null", { kind: "null" });
      default: {
        NUMBER.lastIndex = this.pos;
        const match = NUMBER.exec(this.text);
        if (match === null) throw this.fail("malformed");
        this.charge(VALUE_COST);
        this.pos += match[0].length;
        return { kind: "number", text: match[0] };
      }
    }
  }

  private deeper(depth: number): number {
    if (depth + 1 > this.maxDepth) throw this.fail("too_deep");
    return depth + 1;
  }

  private literal(word: string, value: JsonValue): JsonValue {
    if (!this.text.startsWith(word, this.pos)) throw this.fail("malformed");
    this.charge(VALUE_COST);
    this.pos += word.length;
    return value;
  }

  private array(depth: number): JsonValue {
    this.charge(VALUE_COST);
    this.pos++;
    const items: JsonValue[] = [];
    this.space();
    if (this.text[this.pos] === "]") {
      this.pos++;
      return { kind: "array", items };
    }
    for (;;) {
      this.space();
      items.push(this.value(depth));
      this.space();
      const c = this.text[this.pos++];
      if (c === "]") return { kind: "array", items };
      if (c !== ",") throw this.fail("malformed");
    }
  }

  private object(depth: number): JsonValue {
    this.charge(VALUE_COST);
    this.pos++;
    const entries: (readonly [string, JsonValue])[] = [];
    this.space();
    if (this.text[this.pos] === "}") {
      this.pos++;
      return { kind: "object", entries };
    }
    for (;;) {
      this.space();
      if (this.text[this.pos] !== '"') throw this.fail("malformed");
      const key = this.valueText();
      this.space();
      if (this.text[this.pos++] !== ":") throw this.fail("malformed");
      this.space();
      entries.push([key, this.value(depth)]);
      this.space();
      const c = this.text[this.pos++];
      if (c === "}") {
        this.checkKeys(entries);
        return { kind: "object", entries };
      }
      if (c !== ",") throw this.fail("malformed");
    }
  }

  /**
   * Refuses an object that repeats a key, once it is read (spec 12.3): an object of at most
   * {@link PAIRWISE_KEYS} keys compares them pairwise, a larger one sorts its keys, charged
   * {@link keyRecords} while the sort runs and given back after.
   */
  private checkKeys(entries: readonly (readonly [string, JsonValue])[]): void {
    const records = keyRecords(entries.length);
    this.charge(records);
    const repeated = entries.length > PAIRWISE_KEYS ? repeatsAfterSort(entries) : repeatsPairwise(entries);
    this.remaining += records;
    if (repeated) throw this.fail("duplicate_key");
  }

  /**
   * A string read as a value of its own, as a value and as an object key: its cost, counted over the
   * input up to its closing quote, then its text, built only once the cost is charged (spec 12.3).
   */
  private valueText(): string {
    this.charge(VALUE_COST);
    const open = this.pos;
    this.charge(this.stringLength());
    this.pos = open;
    return this.string();
  }

  /** The UTF-8 length of the string that starts at `pos` once unescaped, read past its closing quote. */
  private stringLength(): number {
    this.pos++;
    let length = 0;
    let start = this.pos;
    for (;;) {
      const c = this.text.charCodeAt(this.pos);
      if (Number.isNaN(c) || c < 0x20) throw this.fail("malformed");
      if (c === 0x22) {
        length += utf8Length(this.text, start, this.pos);
        this.pos++;
        return length;
      }
      if (c !== 0x5c) {
        this.pos++;
        continue;
      }
      length += utf8Length(this.text, start, this.pos) + utf8Length(this.escape());
      start = this.pos;
    }
  }

  private string(): string {
    this.pos++;
    let out = "";
    let start = this.pos;
    for (;;) {
      const c = this.text.charCodeAt(this.pos);
      if (Number.isNaN(c) || c < 0x20) throw this.fail("malformed");
      if (c === 0x22) {
        out += this.text.slice(start, this.pos);
        this.pos++;
        return out;
      }
      if (c !== 0x5c) {
        this.pos++;
        continue;
      }
      out += this.text.slice(start, this.pos);
      out += this.escape();
      start = this.pos;
    }
  }

  private escape(): string {
    const c = this.text[this.pos + 1];
    this.pos += 2;
    switch (c) {
      case '"':
      case "\\":
      case "/":
        return c;
      case "b":
        return "\b";
      case "f":
        return "\f";
      case "n":
        return "\n";
      case "r":
        return "\r";
      case "t":
        return "\t";
      case "u": {
        const unit = this.hex4();
        if (unit >= 0xdc00 && unit <= 0xdfff) throw this.fail("malformed");
        if (unit < 0xd800 || unit > 0xdbff) return String.fromCharCode(unit);
        if (!this.text.startsWith("\\u", this.pos)) throw this.fail("malformed");
        this.pos += 2;
        const low = this.hex4();
        if (low < 0xdc00 || low > 0xdfff) throw this.fail("malformed");
        return String.fromCharCode(unit, low);
      }
      default:
        throw this.fail("malformed");
    }
  }

  private hex4(): number {
    const digits = this.text.slice(this.pos, this.pos + 4);
    if (!/^[0-9a-fA-F]{4}$/.test(digits)) throw this.fail("malformed");
    this.pos += 4;
    return Number.parseInt(digits, 16);
  }
}

function repeatsPairwise(entries: readonly (readonly [string, JsonValue])[]): boolean {
  for (let i = 1; i < entries.length; i++) {
    for (let j = 0; j < i; j++) if (entries[j]?.[0] === entries[i]?.[0]) return true;
  }
  return false;
}

function repeatsAfterSort(entries: readonly (readonly [string, JsonValue])[]): boolean {
  const keys = entries.map(([key]) => key).sort(compareKeys);
  for (let i = 1; i < keys.length; i++) if (keys[i] === keys[i - 1]) return true;
  return false;
}

function compareKeys(a: string, b: string): number {
  if (a === b) return 0;
  return a < b ? -1 : 1;
}

const SHORT_ESCAPES: Readonly<Record<number, string>> = {
  0x22: '\\"',
  0x5c: "\\\\",
  0x08: "\\b",
  0x0c: "\\f",
  0x0a: "\\n",
  0x0d: "\\r",
  0x09: "\\t",
};

/**
 * `text` as a JSON string in RFC 8785 form: `"`, `\` and the control characters escaped, with
 * `\b \f \n \r \t` and lowercase `\u00xx` for the others, and every other character as itself.
 *
 * @throws {@link EncodeError} `lone_surrogate` for text with no UTF-8 form.
 */
export function jsonString(text: string): string {
  refuseLoneSurrogate(text);
  let out = '"';
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c >= 0x20 && c !== 0x22 && c !== 0x5c) continue;
    out += text.slice(start, i) + (SHORT_ESCAPES[c] ?? `\\u${c.toString(16).padStart(4, "0")}`);
    start = i + 1;
  }
  return `${out}${text.slice(start)}"`;
}

/**
 * `x` as a JSON number in RFC 8785 form, which is the ECMAScript `Number` to string conversion:
 * `2`, `1.5`, `1e+21`, and `0` for negative zero.
 *
 * @throws {@link EncodeError} `not_json` for NaN and the infinities, which JSON cannot hold.
 */
export function jsonNumber(x: number): string {
  if (!Number.isFinite(x)) throw new EncodeError("not_json", `${x} has no JSON form`);
  return String(x);
}

/** Orders strings by their code points, which is the order of their UTF-8 bytes. */
export function compareCodePoints(a: string, b: string): number {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    const x = a.charCodeAt(i);
    const y = b.charCodeAt(i);
    if (x === y) continue;
    const xs = x >= 0xd800 && x <= 0xdfff;
    const ys = y >= 0xd800 && y <= 0xdfff;
    if (xs !== ys) return xs ? 1 : -1;
    return x - y;
  }
  return a.length - b.length;
}
