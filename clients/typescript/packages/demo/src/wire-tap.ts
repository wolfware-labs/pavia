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
  readonly direction: "sent" | "received";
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
 * A WebSocket class that tells `report` about every frame it sends and receives, for `connect`'s
 * `WebSocket` option. It extends `Base` and overrides only `send` and `onmessage`, so everything else the
 * client reads and sets (`binaryType`, `protocol`, `bufferedAmount`) is the real socket's. A message that
 * does not split into frames is reported once as `undecodable` and still passed on, so the client's own
 * checks decide what to do with it.
 */
export function tappedWebSocket(
  report: ReportFrame,
  Base: WebSocketConstructor = (globalThis as { WebSocket: WebSocketConstructor }).WebSocket,
): WebSocketConstructor {
  return class TappedWebSocket extends Base {
    #handler: ((event: { readonly data: unknown }) => void) | null = null;

    override send(data: Uint8Array): void {
      reportMessage("sent", data, report);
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
              reportMessage("received", event.data, report);
              handler(event);
            };
    }
  };
}

function reportMessage(direction: TappedFrame["direction"], data: unknown, report: ReportFrame): void {
  const frames = split(data);
  if (frames === undefined) {
    report({ direction, stream: undefined, type: "undecodable", bytes: lengthOf(data) });
    return;
  }
  for (const { stream, frame } of frames) {
    const type = FRAME_NAMES.get(frame.type) ?? String(frame.type);
    report({ direction, stream, type, bytes: payloadLength(frame), method: methodOf(frame) });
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
