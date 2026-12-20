import { type Diag, hexToBytes, parse } from "@pavia/vectors/diag";
import { files } from "@pavia/vectors/files";
import { expect } from "vitest";
import { ByteWriter } from "../src/bytes.js";
import { writeCborItem } from "../src/cbor.js";
import { type CborItem, type CborMap, DataError, EncodeError, StatusError, type Welcome } from "../src/index.js";
import {
  DEFAULT_MAX_FRAME,
  decodeFrame,
  decodeMessage,
  encodeMessages,
  type Frame,
  ProtocolError,
  toRawFrame,
} from "../src/wire/index.js";

export type Json = Record<string, unknown>;

export interface Case {
  readonly id: string;
  readonly c: Json;
}

export { files };

export function cases(kind: string): Case[] {
  const out: Case[] = [];
  for (const { file, doc } of files(kind)) {
    for (const c of doc["cases"] as Json[]) out.push({ id: `${kind}/${file}#${String(c["id"])}`, c });
  }
  return out;
}

export { hexToBytes };

export function value(d: Diag): CborItem {
  switch (d.kind) {
    case "uint":
    case "nint":
    case "text":
    case "bytes":
    case "bool":
    case "float":
      return { kind: d.kind, value: d.value } as CborItem;
    case "null":
      return { kind: "null" };
    case "undefined":
      return { kind: "undefined" };
    case "simple":
      return { kind: "simple", value: d.value };
    case "array":
      return { kind: "array", items: d.items.map(value) };
    case "map":
      return { kind: "map", entries: d.entries.map(([k, v]) => [value(k), value(v)] as const) };
    case "tag":
      return { kind: "tag", tag: d.tag, item: value(d.value) };
    default:
      throw new Error(`no header value for diagnostic ${d.kind}`);
  }
}

export function headerOf(diag: string): CborMap {
  const v = value(parse(diag));
  if (v.kind !== "map") throw new Error("header is not a map");
  return v.entries;
}

export function valueOf(diag: string): CborItem {
  return value(parse(diag));
}

function thrown(f: () => unknown): unknown {
  try {
    f();
  } catch (error) {
    return error;
  }
  throw new Error("expected an error");
}

export function protocolError(f: () => unknown): ProtocolError {
  const error = thrown(f);
  expect(error).toBeInstanceOf(ProtocolError);
  return error as ProtocolError;
}

export function encodeError(f: () => unknown): EncodeError {
  const error = thrown(f);
  expect(error).toBeInstanceOf(EncodeError);
  return error as EncodeError;
}

export function dataError(f: () => unknown): DataError {
  const error = thrown(f);
  expect(error).toBeInstanceOf(DataError);
  return error as DataError;
}

export function statusError(f: () => unknown): StatusError {
  const error = thrown(f);
  expect(error).toBeInstanceOf(StatusError);
  return error as StatusError;
}

/** The error `promise` rejects with, asserted to be a {@link StatusError}. */
export async function failure(promise: Promise<unknown>): Promise<StatusError> {
  const outcome = await promise.then(
    () => undefined,
    (e: unknown) => e,
  );
  expect(outcome).toBeInstanceOf(StatusError);
  return outcome as StatusError;
}

export function concat(parts: readonly Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export const HB = 50;
export const IDLE = 200;
export const CONTRACT = new Uint8Array(32).fill(7);

export function welcome(fields: Partial<Welcome> = {}): Welcome {
  return {
    type: "WELCOME",
    version: 1n,
    codec: "cbor",
    caps: [],
    session: "s1",
    limits: { maxCalls: 100n, maxFrame: BigInt(DEFAULT_MAX_FRAME), maxSubs: 256n, maxDgram: 1100n, window: 262_144n },
    hb: BigInt(HB),
    idle: BigInt(IDLE),
    ...fields,
  };
}

/** The bytes as their own `ArrayBuffer`, the form a browser WebSocket hands to `onmessage`. */
export function arrayBufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

export function message(frame: Frame, stream = 0): Uint8Array {
  return messageOf([{ stream, frame }]);
}

/** One WebSocket message that carries `frames` in order. */
export function messageOf(frames: readonly { readonly stream: number; readonly frame: Frame }[]): Uint8Array {
  const raw = frames.map(({ stream, frame }) => ({ stream, frame: toRawFrame(frame) }));
  const [only, ...rest] = encodeMessages(raw, DEFAULT_MAX_FRAME);
  expect(rest).toEqual([]);
  return only as Uint8Array;
}

export function framesOnStreams(data: Uint8Array): { stream: number; frame: Frame }[] {
  return decodeMessage(data, DEFAULT_MAX_FRAME).map(({ stream, frame }) => ({ stream, frame: decodeFrame(frame) }));
}

export function framesOf(data: Uint8Array): Frame[] {
  return framesOnStreams(data).map(({ frame }) => frame);
}

/** A seeded generator of numbers from 0 inclusive to 1 exclusive (mulberry32), so a failing case can be replayed. */
export function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4_294_967_296;
  };
}

const NULL: CborItem = { kind: "null" };

/**
 * `item` in `cbor` as `encodeData` writes an `any` value, but at any depth, so a test or bench can
 * build the bytes of a value past the 16 encoders check against.
 */
export function written(item: CborItem): Uint8Array {
  const out = new ByteWriter();
  writeCborItem(out, item);
  return out.finish();
}

/** `count` unsigned integers, item `i` holding `i % 24`, each one byte in `cbor`. */
export function residues(count: number): CborItem[] {
  return Array.from({ length: count }, (_, index) => ({ kind: "uint", value: BigInt(index % 24) }));
}

/** `inner` as the key of `levels` maps nested as keys, each with the value null. */
export function chainedKey(levels: number, inner: CborItem): CborItem {
  let key = inner;
  for (let level = 0; level < levels; level++) key = { kind: "map", entries: [[key, NULL]] };
  return key;
}

/**
 * One map of `keys` keys, each an array of `items` {@link residues} that differs from the others
 * only in its last item, the key's index.
 */
export function nearDuplicateKeys(keys: number, items: number): CborItem {
  return {
    kind: "map",
    entries: Array.from({ length: keys }, (_, key): readonly [CborItem, CborItem] => {
      const array = residues(items);
      array[items - 1] = { kind: "uint", value: BigInt(key) };
      return [{ kind: "array", items: array }, NULL];
    }),
  };
}

/**
 * `inner` as the key of `levels` maps nested as keys, each map also keyed by `siblings` two-item
 * arrays `[level, sibling]`, each entry with the value null.
 */
export function ladderKey(levels: number, inner: CborItem, siblings: number): CborItem {
  let key = inner;
  for (let level = 0; level < levels; level++) {
    const entries: (readonly [CborItem, CborItem])[] = [[key, NULL]];
    for (let sibling = 0; sibling < siblings; sibling++) {
      const pair: CborItem[] = [
        { kind: "uint", value: BigInt(level) },
        { kind: "uint", value: BigInt(sibling) },
      ];
      entries.push([{ kind: "array", items: pair }, NULL]);
    }
    key = { kind: "map", entries };
  }
  return key;
}

/**
 * A binary tree of maps keyed by maps, `levels` deep: each map has two keys, its two subtrees, and
 * each leaf is a one-item array holding its own number.
 */
export function treeKey(levels: number, seed = 0n): CborItem {
  if (levels === 0) return { kind: "array", items: [{ kind: "uint", value: seed }] };
  return {
    kind: "map",
    entries: [
      [treeKey(levels - 1, seed * 2n), NULL],
      [treeKey(levels - 1, seed * 2n + 1n), NULL],
    ],
  };
}

const NOTHING = new Uint8Array(0);

/** One frame of each of the 30 types, EXTENSION last. */
export const EVERY_FRAME: readonly Frame[] = [
  { type: "HELLO", versions: [1n], codecs: ["cbor"] },
  welcome(),
  { type: "REJECT", code: 1n, msg: "no" },
  { type: "PING", data: NOTHING },
  { type: "PONG", data: NOTHING },
  { type: "GOAWAY", code: 1n, msg: "bye" },
  { type: "CLOSE", code: 0n },
  { type: "AUTH_REFRESH", rid: 1n, auth: { scheme: "bearer", token: "t" } },
  { type: "AUTH_RESULT", rid: 1n, code: 0n },
  { type: "ACK", ack: new Map([[1n, 1n]]) },
  { type: "AUTH_EXPIRING", expires: 1n },
  { type: "REQUEST_ERROR", rid: 1n, code: 1n, msg: "no" },
  { type: "CALL", method: "chat/send", shape: 0n, data: NOTHING },
  { type: "ITEM", data: NOTHING },
  { type: "END" },
  { type: "RESULT", data: NOTHING },
  { type: "ERROR", code: 13n, msg: "no", data: NOTHING },
  { type: "CANCEL" },
  { type: "CREDIT", credit: 65_536n },
  { type: "NOTIFY", method: "chat/typing", data: NOTHING },
  { type: "LANE_OPEN", lane: 1n },
  { type: "SUBSCRIBE", rid: 2n, channel: "room", data: NOTHING },
  { type: "SUBSCRIBED", rid: 2n, channel: "room", epoch: "e", offset: 0n, data: NOTHING },
  { type: "UNSUBSCRIBE", rid: 3n, channel: "room" },
  { type: "UNSUBSCRIBED", channel: "room", form: { rid: 3n } },
  { type: "PUBLICATION", channel: "room", offset: 0n, data: NOTHING },
  { type: "PRESENCE", channel: "room", kind: 0n, data: NOTHING },
  { type: "DATAGRAM", key: 1n, seq: 1n, data: NOTHING },
  { type: "DGRAM_BIND", key: 1n, name: "pos" },
  { type: "EXTENSION", frameType: 0x80, header: Uint8Array.of(0xa0), data: NOTHING },
];

/**
 * Gives the real `signal` an own `addEventListener` that runs `touch` and then registers the listener as
 * usual, and returns that same signal.
 */
export function listening(signal: AbortSignal, touch: () => void): AbortSignal {
  Object.defineProperty(signal, "addEventListener", {
    value: (...args: Parameters<AbortSignal["addEventListener"]>) => {
      touch();
      EventTarget.prototype.addEventListener.apply(signal, args);
    },
  });
  return signal;
}
