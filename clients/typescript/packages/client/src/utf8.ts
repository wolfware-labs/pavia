import { EncodeError } from "./errors.js";

const LONE_SURROGATE = /\p{Surrogate}/u;
const UTF8_ENCODER = new TextEncoder();
const UTF8_DECODER = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

/**
 * Refuses `text` when it holds a lone UTF-16 surrogate, which has no UTF-8 form and which
 * `TextEncoder` would replace with U+FFFD.
 *
 * @throws {@link EncodeError} `lone_surrogate`.
 */
export function refuseLoneSurrogate(text: string): void {
  if (LONE_SURROGATE.test(text)) {
    throw new EncodeError("lone_surrogate", "text holds a lone UTF-16 surrogate, which has no UTF-8 form");
  }
}

/**
 * The UTF-8 bytes of `text`.
 *
 * @throws {@link EncodeError} `lone_surrogate`, as {@link refuseLoneSurrogate}.
 */
export function utf8Of(text: string): Uint8Array {
  refuseLoneSurrogate(text);
  return UTF8_ENCODER.encode(text);
}

/**
 * `text` cut to at most `max` UTF-8 bytes on a character boundary, or `undefined` when it holds a
 * lone surrogate and so has no UTF-8 form.
 */
export function cutUtf8(text: string, max: number): string | undefined {
  let bytes: Uint8Array;
  try {
    bytes = utf8Of(text);
  } catch {
    return undefined;
  }
  if (bytes.length <= max) return text;
  let end = max;
  while (end > 0 && ((bytes[end] as number) & 0xc0) === 0x80) end--;
  return textOfUtf8(bytes.subarray(0, end));
}

/**
 * How many UTF-8 bytes `text`, or its code units from `start` up to `end`, take, without encoding
 * or slicing it. A lone surrogate counts 3, as the U+FFFD that `TextEncoder` would write for it, and
 * so does half of a pair the range cuts.
 */
export function utf8Length(text: string, start = 0, end = text.length): number {
  let length = 0;
  for (let i = start; i < end; i++) {
    const unit = text.charCodeAt(i);
    if (unit < 0x80) length += 1;
    else if (unit < 0x800) length += 2;
    else if (unit >= 0xd800 && unit <= 0xdbff && i + 1 < end && isLowSurrogate(text.charCodeAt(i + 1))) {
      length += 4;
      i++;
    } else length += 3;
  }
  return length;
}

function isLowSurrogate(unit: number): boolean {
  return unit >= 0xdc00 && unit <= 0xdfff;
}

/** The text of `bytes`, or `undefined` when they are not valid UTF-8. A byte order mark is kept. */
export function textOfUtf8(bytes: Uint8Array): string | undefined {
  try {
    return UTF8_DECODER.decode(bytes);
  } catch {
    return undefined;
  }
}
