import { CloseCode, connect, type Ending } from "@pavia/client";
import { PeerClient } from "./contract.js";

const HALF_WAY = 500n;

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
  const limits = { window: 65_536n, maxFrame: 65_536n };
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"], limits });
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
