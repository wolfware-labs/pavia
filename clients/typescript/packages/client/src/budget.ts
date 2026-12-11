/**
 * What one decoded value costs before its own text or bytes (spec 12.3): 32 bytes for each value,
 * map key and tag. It is the protocol's accounting unit, not the size of a JavaScript object, and
 * every runtime charges it alike, so all of them refuse the same data sections; `pavia-proto`
 * asserts that its `Value` fits in it.
 */
export const VALUE_COST = 32;

/**
 * The most keys of an object or a map whose repeated keys are found by comparing each pair in place
 * (spec 12.3), 120 comparisons at most; a `json` object past it is checked by sorting its keys, and a
 * `cbor` map by a set per kind of key. A set per map made `data/decode/cbor_map_any` about 2.7 times
 * as slow as with no check.
 */
export const PAIRWISE_KEYS = 16;

/**
 * What the check for a repeated key holds for each key of an object past {@link PAIRWISE_KEYS}
 * keys while it runs (spec 12.3): one sorted record, 32 bytes, as `pavia-proto` charges.
 */
export const KEY_RECORD = 32;

/**
 * What the check for a repeated key of an object of `keys` keys holds while it runs: a record for
 * each key past {@link PAIRWISE_KEYS}, and nothing for fewer, which are compared in place.
 */
export function keyRecords(keys: number): number {
  return keys > PAIRWISE_KEYS ? keys * KEY_RECORD : 0;
}

/** How many frames of decoded data a receiver holds by default: 8 × its `max_frame` (spec 16). */
export const DECODED_PER_FRAME = 8;

/**
 * The decoded-size limit of a receiver whose `max_frame` is `maxFrame`: {@link DECODED_PER_FRAME}
 * × `maxFrame` (spec 16).
 */
export function decodedBudget(maxFrame: number): number {
  return DECODED_PER_FRAME * maxFrame;
}

/**
 * The least a decoded-size limit may be for a receiver whose `max_frame` is `maxFrame`: one text
 * string a frame can carry, `maxFrame` less one byte, as a value of its own (spec 12.3).
 */
export function decodedFloor(maxFrame: number): number {
  return VALUE_COST + maxFrame - 1;
}
