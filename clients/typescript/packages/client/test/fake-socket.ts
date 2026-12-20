import { vi } from "vitest";
import { type ConnectOptions, connect, type WebSocketLike, type Welcome } from "../src/index.js";
import { type Frame } from "../src/wire/index.js";
import { arrayBufferOf, framesOnStreams, message, messageOf, welcome } from "./support.js";

export class FakeSocket implements WebSocketLike {
  static last: FakeSocket | undefined;
  static count = 0;
  binaryType = "blob";
  protocol = "";
  bufferedAmount = 0;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: { readonly data: unknown }) => void) | null = null;
  onclose: ((event: { readonly code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  readonly sentOn: { readonly stream: number; readonly frame: Frame }[] = [];
  closedWith: { code: number | undefined; reason: string | undefined } | undefined;

  constructor(
    readonly url: string,
    readonly protocols: string | string[],
  ) {
    FakeSocket.last = this;
    FakeSocket.count++;
  }

  get sent(): Frame[] {
    return this.sentOn.map(({ frame }) => frame);
  }

  send(data: Uint8Array): void {
    this.sentOn.push(...framesOnStreams(data));
  }

  close(code?: number, reason?: string): void {
    this.closedWith = { code, reason };
  }

  open(protocol = "pavia.1"): void {
    this.protocol = protocol;
    this.onopen?.({});
  }

  receive(frame: Frame, stream = 0): void {
    this.onmessage?.({ data: arrayBufferOf(message(frame, stream)) });
  }

  /** Receives `frames` in one message, so the session reads them all before any reaches its owner. */
  receiveTogether(...frames: { readonly stream: number; readonly frame: Frame }[]): void {
    this.onmessage?.({ data: arrayBufferOf(messageOf(frames)) });
  }

  drop(code: number): void {
    this.onclose?.({ code });
  }
}

export function options(extra: Partial<ConnectOptions> = {}): ConnectOptions {
  return { WebSocket: FakeSocket, now: () => Date.now(), warn: () => {}, ...extra };
}

export function socket(): FakeSocket {
  return FakeSocket.last as FakeSocket;
}

export async function established(extra: Partial<ConnectOptions> = {}, fields: Partial<Welcome> = {}) {
  const pending = connect("wss://example.test/rt", options(extra));
  socket().open();
  socket().receive(welcome(fields));
  return { connection: await pending, ws: socket() };
}

/** WELCOME heartbeat and idle times no test reaches, so no PING or idle close gets in the way. */
export const QUIET = { hb: 60_000n, idle: 600_000n };

/**
 * {@link established} with a {@link QUIET} WELCOME (plus `fields`), after the timers due at once
 * have run. Needs fake timers.
 */
export async function establishedQuietly(fields: Partial<Welcome> = {}, extra: Partial<ConnectOptions> = {}) {
  const opened = await established(extra, { ...QUIET, ...fields });
  vi.advanceTimersByTime(0);
  return opened;
}

/** {@link establishedQuietly} on a session that requested `streams` and whose WELCOME grants it. */
export function establishedStreaming(fields: Partial<Welcome> = {}) {
  return establishedQuietly({ caps: ["streams"], ...fields }, { caps: ["streams"] });
}
