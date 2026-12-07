import { CloseCode, connect, type Connection, type Ending, type ServerStreamSignature } from "@pavia/client";

const COUNT: ServerStreamSignature = { method: "peer/count", params: ["u64"], yields: "u64", types: {} };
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

function summarize(ending: Ending): EndingSummary {
  return ending.kind === "closed" ? { kind: ending.kind, by: ending.by, code: ending.code } : { kind: ending.kind };
}

async function collect(connection: Connection, to: bigint): Promise<string[]> {
  const items: string[] = [];
  for await (const n of connection.serverStream<bigint>(COUNT, [to])) items.push(n.toString());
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
  const idle = connection.welcome.idle.toString();
  const all = await collect(connection, 5n);
  const half: string[] = [];
  for await (const n of connection.serverStream<bigint>(COUNT, [1000n])) {
    half.push(n.toString());
    if (n === HALF_WAY) break;
  }
  const again = await collect(connection, 2n);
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
  let count = 0;
  let last = "";
  for await (const n of connection.serverStream<bigint>(COUNT, [25_000n])) {
    count += 1;
    last = n.toString();
  }
  const again = await collect(connection, 2n);
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { count, last, again, ending: summarize(ending) };
}
