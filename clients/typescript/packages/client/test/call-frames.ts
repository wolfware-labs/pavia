import { type StatusCode } from "../src/index.js";
import { type ContractType } from "../src/generated/index.js";
import { encodeData, type Frame } from "../src/wire/index.js";

/** The named types the call tests' signatures use: `Problem`, a declared error type. */
export const TYPES = { Problem: { struct: { fields: [{ name: "reason", type: "string" as const }] } } };

/** `value` encoded as `type` in the cbor codec, with {@link TYPES}. */
export function data(type: ContractType, value: unknown): Uint8Array {
  return encodeData(type, TYPES, value, "cbor");
}

/** A server ITEM carrying `value` as `type`. */
export function item(value: unknown, type: ContractType = "u32"): Frame {
  return { type: "ITEM", data: data(type, value) };
}

/** A server ERROR with status `code`, the message "no" and no detail, unless `fields` say otherwise. */
export function error(code: StatusCode | bigint, fields: Partial<Extract<Frame, { type: "ERROR" }>> = {}): Frame {
  return { type: "ERROR", code: BigInt(code), msg: "no", data: new Uint8Array(), ...fields };
}

/** A server END with no metadata. */
export const END: Frame = { type: "END" };

/** The iterator of `iterable`, as `for await` takes it. */
export function iterate<T>(iterable: AsyncIterable<T>): AsyncIterator<T> {
  return iterable[Symbol.asyncIterator]();
}
