import { encodeMessages, FrameType, payloadLength, type RawFrame, toRawFrame, type WsFrame } from "@pavia/client";
import { describe, expect, it } from "vitest";
import { RoundTrips, type TappedFrame, tappedWebSocket } from "../src/wire-tap.js";

type Listener = ((event: { readonly data: unknown }) => void) | null;

class FakeSocket {
  readonly sent: Uint8Array[] = [];
  readonly protocol = "pavia.1";
  readonly bufferedAmount = 0;
  binaryType = "blob";
  onopen: ((event: unknown) => void) | null = null;
  onclose: ((event: { readonly code: number }) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  #onmessage: Listener = null;

  constructor(
    readonly url: string,
    readonly protocols: string | string[],
  ) {}

  get onmessage(): Listener {
    return this.#onmessage;
  }

  set onmessage(listener: Listener) {
    this.#onmessage = listener;
  }

  send(data: Uint8Array): void {
    this.sent.push(data);
  }

  close(): void {}

  deliver(data: unknown): void {
    this.#onmessage?.({ data });
  }
}

const DATA = Uint8Array.from([1, 2, 3]);

function call(method: string): RawFrame {
  return toRawFrame({ type: "CALL", method, shape: 0n, data: DATA });
}

function message(...frames: WsFrame[]): Uint8Array {
  const [only, ...rest] = encodeMessages(frames);
  if (only === undefined || rest.length > 0) throw new Error("the frames do not fit one message");
  return only;
}

const READING = 7;

function tapped(now: () => number = () => READING): { socket: FakeSocket; seen: TappedFrame[] } {
  const seen: TappedFrame[] = [];
  const Socket = tappedWebSocket((frame) => seen.push(frame), FakeSocket, now);
  const socket = new Socket("ws://host/rt", "pavia.1") as FakeSocket;
  socket.onmessage = () => {};
  return { socket, seen };
}

describe("tappedWebSocket", () => {
  it("leaves the socket to its base: constructor arguments, binaryType and protocol", () => {
    const { socket } = tapped();
    socket.binaryType = "arraybuffer";
    expect([socket.url, socket.protocols, socket.binaryType, socket.protocol]).toEqual([
      "ws://host/rt",
      "pavia.1",
      "arraybuffer",
      "pavia.1",
    ]);
  });

  it("reports a sent frame with its stream, type, size and method, and sends the same bytes", () => {
    const { socket, seen } = tapped();
    const bytes = message({ stream: 4, frame: call("greeting/hello") });
    socket.send(bytes);
    expect(socket.sent).toEqual([bytes]);
    expect(seen).toEqual([
      {
        direction: "sent",
        at: READING,
        stream: 4,
        type: "CALL",
        bytes: payloadLength(call("greeting/hello")),
        method: "greeting/hello",
      },
    ]);
  });

  it("reports every frame of a message, each with its own stream", () => {
    const { socket, seen } = tapped();
    const end = toRawFrame({ type: "END" });
    socket.send(message({ stream: 2, frame: call("a/b") }, { stream: 2, frame: end }));
    expect(seen.map(({ stream, type }) => [stream, type])).toEqual([
      [2, "CALL"],
      [2, "END"],
    ]);
  });

  it("reports a received frame before the client's handler runs, and hands it the event unchanged", () => {
    const { socket, seen } = tapped();
    const order: string[] = [];
    const received: unknown[] = [];
    socket.onmessage = (event) => {
      order.push(`handler after ${seen.length} reported`);
      received.push(event.data);
    };
    const end = toRawFrame({ type: "END" });
    const bytes = message({ stream: 4, frame: end });
    socket.deliver(bytes);
    expect(order).toEqual(["handler after 1 reported"]);
    expect(received).toEqual([bytes]);
    expect(seen).toEqual([
      { direction: "received", at: READING, stream: 4, type: "END", bytes: payloadLength(end) },
    ]);
  });

  it("stamps every frame of one message with one reading of the clock", () => {
    let readings = 0;
    const { socket, seen } = tapped(() => ++readings);
    const end = toRawFrame({ type: "END" });
    socket.send(message({ stream: 2, frame: call("a/b") }, { stream: 2, frame: end }));
    expect(seen.map(({ at }) => at)).toEqual([1, 1]);
    expect(readings).toBe(1);
    socket.deliver(message({ stream: 2, frame: end }, { stream: 4, frame: end }));
    expect(seen.map(({ at }) => at)).toEqual([1, 1, 2, 2]);
    expect(readings).toBe(2);
    socket.deliver(Uint8Array.from([0, 1, 2]));
    expect(seen.map(({ at }) => at)).toEqual([1, 1, 2, 2, 3]);
    expect(readings).toBe(3);
  });

  it("gives back the handler the client set, and clears it with null", () => {
    const { socket } = tapped();
    const handler: Listener = () => {};
    socket.onmessage = handler;
    expect(socket.onmessage).toBe(handler);
    socket.onmessage = null;
    expect(socket.onmessage).toBeNull();
    expect(() => socket.deliver(message({ stream: 0, frame: toRawFrame({ type: "END" }) }))).not.toThrow();
  });

  it("shows a type outside the registry as its number, without a method", () => {
    const { socket, seen } = tapped();
    const unknown: RawFrame = { type: 0x7f, flags: 0, header: new Uint8Array(0), data: DATA };
    expect(Object.values(FrameType)).not.toContain(0x7f);
    socket.deliver(message({ stream: 6, frame: unknown }));
    expect(seen).toEqual([
      { direction: "received", at: READING, stream: 6, type: "127", bytes: payloadLength(unknown) },
    ]);
  });

  it("shows a frame whose header does not parse without its method and still reports the others", () => {
    const { socket, seen } = tapped();
    const broken: RawFrame = { type: FrameType.CALL, flags: 0, header: Uint8Array.from([0xff]), data: DATA };
    socket.deliver(message({ stream: 2, frame: broken }, { stream: 2, frame: toRawFrame({ type: "END" }) }));
    expect(seen.map(({ type, method }) => [type, method])).toEqual([
      ["CALL", undefined],
      ["END", undefined],
    ]);
  });

  it("names the method of a NOTIFY", () => {
    const { socket, seen } = tapped();
    const notify = toRawFrame({ type: "NOTIFY", method: "callback/notice", data: DATA });
    socket.deliver(message({ stream: 0, frame: notify }));
    expect(seen.map(({ type, method }) => [type, method])).toEqual([["NOTIFY", "callback/notice"]]);
  });

  it("reports a message that does not split once as undecodable and still delivers it", () => {
    const { socket, seen } = tapped();
    const delivered: unknown[] = [];
    socket.onmessage = (event) => delivered.push(event.data);
    const garbage = Uint8Array.from([0, 1, 2]);
    socket.deliver(garbage);
    socket.deliver("text");
    expect(delivered).toEqual([garbage, "text"]);
    expect(seen).toEqual([
      { direction: "received", at: READING, stream: undefined, type: "undecodable", bytes: 3 },
      { direction: "received", at: READING, stream: undefined, type: "undecodable", bytes: 4 },
    ]);
  });

  it("reports an outgoing message that does not split as undecodable and still sends it", () => {
    const { socket, seen } = tapped();
    const garbage = Uint8Array.from([0, 1, 2]);
    socket.send(garbage);
    expect(socket.sent).toEqual([garbage]);
    expect(seen).toEqual([
      { direction: "sent", at: READING, stream: undefined, type: "undecodable", bytes: 3 },
    ]);
  });
});

describe("RoundTrips", () => {
  const sent = (stream: number, type = "ITEM"): TappedFrame => ({ direction: "sent", at: 0, stream, type, bytes: 1 });
  const received = (stream: number, type = "ITEM"): TappedFrame => ({ direction: "received", at: 0, stream, type, bytes: 1 });

  function clock(): { now: () => number; at: (time: number) => void } {
    let time = 0;
    return { now: () => time, at: (next) => void (time = next) };
  }

  it("times a received ITEM from the sent ITEM on the same stream", () => {
    const { now, at } = clock();
    const trips = new RoundTrips(now);
    at(100);
    expect(trips.observe(sent(4))).toBeUndefined();
    at(112.5);
    expect(trips.observe(received(4))).toBe(12.5);
  });

  it("pairs the items of a stream in the order they were sent", () => {
    const { now, at } = clock();
    const trips = new RoundTrips(now);
    at(0);
    trips.observe(sent(4));
    at(10);
    trips.observe(sent(4));
    at(15);
    expect(trips.observe(received(4))).toBe(15);
    at(40);
    expect(trips.observe(received(4))).toBe(30);
  });

  it("keeps the streams apart", () => {
    const { now, at } = clock();
    const trips = new RoundTrips(now);
    at(0);
    trips.observe(sent(4));
    at(5);
    trips.observe(sent(6));
    at(9);
    expect(trips.observe(received(6))).toBe(4);
    expect(trips.observe(received(4))).toBe(9);
  });

  it("times only ITEM frames", () => {
    const { now, at } = clock();
    const trips = new RoundTrips(now);
    at(0);
    trips.observe(sent(4, "CALL"));
    trips.observe(sent(4, "END"));
    at(7);
    expect(trips.observe(received(4, "RESULT"))).toBeUndefined();
    expect(trips.observe(received(4))).toBeUndefined();
  });

  it("has no time for a received ITEM nothing was sent for", () => {
    expect(new RoundTrips(() => 3).observe(received(8))).toBeUndefined();
  });

  it("has no time for a message that did not split", () => {
    const trips = new RoundTrips(() => 3);
    expect(trips.observe({ direction: "sent", at: 0, stream: undefined, type: "ITEM", bytes: 1 })).toBeUndefined();
    expect(trips.observe({ direction: "received", at: 0, stream: undefined, type: "ITEM", bytes: 1 })).toBeUndefined();
  });
});
