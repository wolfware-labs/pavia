/**
 * What one decoded value costs before its own text or bytes (spec 12.3). It is pavia-proto's
 * `size_of::<Value>()`, 32 bytes, and an accounting unit of the protocol, not the size of a
 * JavaScript object: every runtime charges it alike, so all of them refuse the same data sections.
 */
export const VALUE_COST = 32;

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
