import {
  decodeFrame,
  decodeMessage,
  FrameType,
  payloadLength,
  type WebSocketConstructor,
  type WsFrame,
} from "@pavia/client";

/** The largest `max_frame` a session can negotiate; the tap observes frames and never enforces a limit. */
const MAX_FRAME_CEILING = 2 ** 31;

const FRAME_NAMES: ReadonlyMap<number, string> = new Map(Object.entries(FrameType).map(([name, type]) => [type, name]));

/** One frame that crossed the socket, as the page shows it in a log. */
export interface TappedFrame {
  /** Whether the page sent the frame or received it. */
  readonly direction: "sent" | "received";
  /** The time in milliseconds when the tap saw the message, read once per message before it is decoded or reported. */
  readonly at: number;
  /** The stream the frame belongs to; `undefined` for a message that did not split into frames. */
  readonly stream: number | undefined;
  /** The frame type's name, its number when it is not registered, or `undecodable`. */
  readonly type: string;
  /** The payload length in bytes, or the whole message's length when it did not split. */
  readonly bytes: number;
  /** The method a CALL or NOTIFY names. */
  readonly method?: string | undefined;
}

export type ReportFrame = (frame: TappedFrame) => void;

/**
 * Times the ITEMs a page sends against the ITEMs that come back, from what the tap reports: the wire time of an
 * item is the `at` of the received ITEM minus the `at` of the sent ITEM it answers, and `take` gives the times in
 * the order the replies arrived. Each stream answers in the order it was sent, as `chat/echo` does.
 *
 * The time runs from the page's `send` call to its message event for the reply. On this machine the server and the
 * proxy take under 1 ms, and Chromium adds about 13 ms after a real click. Times come out in reply order, which fits
 * one call open at a time.
 */
export class RoundTrips {
  readonly #sent = new Map<number, number[]>();
  readonly #times: number[] = [];

  /** Keeps the `at` of a sent ITEM, or queues the wire time of a received ITEM it answers. Any other frame is ignored. */
  observe({ direction, at, stream, type }: TappedFrame): void {
    if (type !== "ITEM" || stream === undefined) return;
    if (direction === "sent") {
      const times = this.#sent.get(stream);
      if (times === undefined) this.#sent.set(stream, [at]);
      else times.push(at);
      return;
    }
    const sentAt = this.#sent.get(stream)?.shift();
    if (sentAt !== undefined) this.#times.push(at - sentAt);
  }

  /** The oldest wire time in milliseconds that has not been taken, or `undefined` when there is none. */
  take(): number | undefined {
    return this.#times.shift();
  }
}

/**
 * A WebSocket class that tells `report` about every frame it sends and receives, for `connect`'s
 * `WebSocket` option. It extends `Base` and overrides only `send` and `onmessage`, so everything else the
 * client reads and sets (`binaryType`, `protocol`, `bufferedAmount`) is the real socket's. A message that
 * does not split into frames is reported once as `undecodable` and still passed on, so the client's own
 * checks decide what to do with it. `now` is read once per message, first, and stamps all its frames.
 */
export function tappedWebSocket(
  report: ReportFrame,
  Base: WebSocketConstructor = (globalThis as { WebSocket: WebSocketConstructor }).WebSocket,
  now: () => number = () => performance.now(),
): WebSocketConstructor {
  return class TappedWebSocket extends Base {
    #handler: ((event: { readonly data: unknown }) => void) | null = null;

    override send(data: Uint8Array): void {
      reportMessage("sent", data, report, now);
      super.send(data);
    }

    override get onmessage() {
      return this.#handler;
    }

    override set onmessage(handler) {
      this.#handler = handler;
      super.onmessage =
        handler === null
          ? null
          : (event) => {
              reportMessage("received", event.data, report, now);
              handler(event);
            };
    }
  };
}

function reportMessage(
  direction: TappedFrame["direction"],
  data: unknown,
  report: ReportFrame,
  now: () => number,
): void {
  const at = now();
  const frames = split(data);
  if (frames === undefined) {
    report({ direction, at, stream: undefined, type: "undecodable", bytes: lengthOf(data) });
    return;
  }
  for (const { stream, frame } of frames) {
    const type = FRAME_NAMES.get(frame.type) ?? String(frame.type);
    report({ direction, at, stream, type, bytes: payloadLength(frame), method: methodOf(frame) });
  }
}

function split(data: unknown): WsFrame[] | undefined {
  try {
    return decodeMessage(data as Uint8Array | ArrayBuffer | string, MAX_FRAME_CEILING);
  } catch {
    return undefined;
  }
}

function methodOf(frame: WsFrame["frame"]): string | undefined {
  try {
    const decoded = decodeFrame(frame);
    return decoded.type === "CALL" || decoded.type === "NOTIFY" ? decoded.method : undefined;
  } catch {
    return undefined;
  }
}

function lengthOf(data: unknown): number {
  if (typeof data === "string") return data.length;
  if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) return data.byteLength;
  return 0;
}
