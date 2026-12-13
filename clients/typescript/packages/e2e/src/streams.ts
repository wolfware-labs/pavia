import { CloseCode, connect, type Ending } from "@pavia/client";
import { PeerClient } from "./contract.js";

const HALF_WAY = 500n;
/** The 64 KiB floor of both limits, so a stream runs out of credit after a few items. */
const FLOOR_LIMITS = { window: 65_536n, maxFrame: 65_536n };

/** How a session ended, with the fields JSON can carry. */
export interface EndingSummary {
  kind: string;
  by?: string | undefined;
  code?: number | undefined;
}

/** Result of {@link countAndBreak}; numbers are decimal strings. */
export interface CountAndBreakRun {
  idle: string;
  all: string[];
  half: string[];
  again: string[];
  ending: EndingSummary;
}

/** Result of {@link pastCredit}; numbers are decimal strings. */
export interface PastCreditRun {
  count: number;
  last: string;
  again: string[];
  ending: EndingSummary;
}

/** Result of {@link upload}; counts are decimal strings. */
export interface UploadRun {
  taken: string;
  again: string;
  ending: EndingSummary;
}

/** Result of {@link echo}; `mismatches` holds the index of each chunk that came back different. */
export interface EchoRun {
  echoed: number;
  again: number;
  mismatches: number[];
  ending: EndingSummary;
}

/**
 * Result of {@link slowConsumer}; `samples` holds, per pulled item, the items the server admitted and the page had
 * not pulled.
 */
export interface SlowConsumerRun {
  samples: number[];
  items: number;
  sizes: number[];
  ending: EndingSummary;
}

const SLOW_ITEMS = 40n;
const SLOW_ITEM_BYTES = 16_381n;
const SLOW_PAUSE_MS = 100;
const CHUNK_BYTES = 8_192;
const CHUNKS_PAST_CREDIT = 300;
const CHUNKS_AFTER = 3;

function summarize(ending: Ending): EndingSummary {
  return ending.kind === "closed" ? { kind: ending.kind, by: ending.by, code: ending.code } : { kind: ending.kind };
}

async function collect(peer: PeerClient, to: bigint): Promise<string[]> {
  const items: string[] = [];
  for await (const n of peer.count(to)) items.push(n.toString());
  return items;
}

/**
 * Reads the idle timeout the WELCOME granted, counts to 5, counts to 1000 and
 * breaks at 500, counts to 2 on the same connection, then closes it.
 *
 * @param url The `ws://` URL of the peer's `/rt` endpoint.
 */
export async function countAndBreak(url: string): Promise<CountAndBreakRun> {
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"] });
  const peer = new PeerClient(connection);
  const idle = connection.welcome.idle.toString();
  const all = await collect(peer, 5n);
  const half: string[] = [];
  for await (const n of peer.count(1000n)) {
    half.push(n.toString());
    if (n === HALF_WAY) break;
  }
  const again = await collect(peer, 2n);
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { idle, all, half, again, ending: summarize(ending) };
}

/**
 * Counts to 25,000 under a 64 KiB window, so the server waits for CREDIT
 * grants, then counts to 2 on the same connection and closes it.
 *
 * @param url The `ws://` URL of the peer's `/rt` endpoint.
 */
export async function pastCredit(url: string): Promise<PastCreditRun> {
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"], limits: FLOOR_LIMITS });
  const peer = new PeerClient(connection);
  let count = 0;
  let last = "";
  for await (const n of peer.count(25_000n)) {
    count += 1;
    last = n.toString();
  }
  const again = await collect(peer, 2n);
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { count, last, again, ending: summarize(ending) };
}

async function* chunks(count: number): AsyncGenerator<Uint8Array> {
  for (let index = 0; index < count; index += 1) yield new Uint8Array(CHUNK_BYTES).fill(index % 256);
}

/**
 * Uploads 300 chunks of 8 KiB, past the server's starting credit, so the
 * client waits for CREDIT grants, uploads 3 more on the same connection, then
 * closes it.
 *
 * @param url The `ws://` URL of the peer's `/rt` endpoint.
 */
export async function upload(url: string): Promise<UploadRun> {
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"] });
  const peer = new PeerClient(connection);
  const taken = await peer.upload(chunks(CHUNKS_PAST_CREDIT));
  const again = await peer.upload(chunks(CHUNKS_AFTER));
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { taken: taken.toString(), again: again.toString(), ending: summarize(ending) };
}

async function echoed(peer: PeerClient, count: number, mismatches: number[]): Promise<number> {
  let index = 0;
  for await (const item of peer.echo(chunks(count))) {
    const expected = index % 256;
    if (item.length !== CHUNK_BYTES || item.some((byte) => byte !== expected)) mismatches.push(index);
    index += 1;
  }
  return index;
}

/**
 * Echoes 300 chunks of 8 KiB, past both starting credits, checks each chunk
 * that comes back against the one sent, echoes 3 more on the same connection,
 * then closes it.
 *
 * @param url The `ws://` URL of the peer's `/rt` endpoint.
 */
export async function echo(url: string): Promise<EchoRun> {
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"] });
  const peer = new PeerClient(connection);
  const mismatches: number[] = [];
  const first = await echoed(peer, CHUNKS_PAST_CREDIT, mismatches);
  const again = await echoed(peer, CHUNKS_AFTER, mismatches);
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { echoed: first, again, mismatches, ending: summarize(ending) };
}

function pause(milliseconds: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

/**
 * Pulls 40 items of 16,381 bytes under a 64 KiB window, pausing 100 ms after each, and after each pause asks the
 * server how many items the flood has had admitted. A sample is that count less the items pulled so far. The
 * server holds at most one more item for the stream than the count shows, the latest one parked for credit.
 *
 * @param url The `ws://` URL of the peer's `/rt` endpoint.
 * @param tag The tag the server counts this flood under; it must be unique among the floods the server runs.
 */
export async function slowConsumer(url: string, tag: string): Promise<SlowConsumerRun> {
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"], limits: FLOOR_LIMITS });
  const peer = new PeerClient(connection);
  const samples: number[] = [];
  const sizes = new Set<number>();
  let pulled = 0;
  for await (const item of peer.flood(tag, SLOW_ITEMS, SLOW_ITEM_BYTES)) {
    pulled += 1;
    sizes.add(item.length);
    await pause(SLOW_PAUSE_MS);
    samples.push(Number(await peer.admitted(tag)) - pulled);
  }
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { samples, items: pulled, sizes: [...sizes], ending: summarize(ending) };
}
