import { type Diag, parse } from "./diag.js";

type Step = Record<string, unknown>;

const CALL = 16;
const RESULT = 19;
const ERROR = 20;
const CREDIT = 22;
const SHAPE = 5n;
const SERVER_STREAM = 1n;

/**
 * The indexes of the `send` steps of a client script that break the rule for server streams: each `send` on
 * an odd stream is the client's one RESULT or ERROR, sent once (no `repeat` above 1), to an earlier server
 * CALL not answered yet. An `expect` of a CALL opens a server stream only above the highest server stream
 * seen before it on the transport (spec 6.1); `close_transport` ends the calls still open and starts the
 * stream numbering again.
 */
export function straySends(steps: readonly Step[]): number[] {
  const called = new Set<number>();
  let highest = 0;
  const stray: number[] = [];
  steps.forEach((step, i) => {
    const [verb, body] = Object.entries(step)[0] as [string, Step];
    if (verb === "close_transport") {
      called.clear();
      highest = 0;
      return;
    }
    const stream = body.stream;
    if (typeof stream !== "number" || stream % 2 !== 1) return;
    if (verb === "expect" && body.type === CALL && stream > highest) {
      highest = stream;
      called.add(stream);
    }
    const once = body.repeat === undefined || body.repeat === 1;
    if (verb === "send" && !((body.type === RESULT || body.type === ERROR) && once && called.delete(stream))) {
      stray.push(i);
    }
  });
  return stray;
}

/**
 * The indexes of the `send` steps of a client script that send CREDIT on a stream with no server-stream call:
 * a client grants credit only where ITEMs come back to it (spec 6.4), so each CREDIT `send` follows a `send` of
 * CALL with shape 1 (header key 5) on the same stream, earlier on the transport. `close_transport` ends the
 * calls still open.
 */
export function strayCredits(steps: readonly Step[]): number[] {
  const streaming = new Set<number>();
  const stray: number[] = [];
  steps.forEach((step, i) => {
    const [verb, body] = Object.entries(step)[0] as [string, Step];
    if (verb === "close_transport") return streaming.clear();
    if (verb !== "send" || typeof body.stream !== "number") return;
    if (body.type === CALL && typeof body.header === "string" && shapeOf(parse(body.header)) === SERVER_STREAM) {
      streaming.add(body.stream);
    }
    if (body.type === CREDIT && !streaming.has(body.stream)) stray.push(i);
  });
  return stray;
}

function shapeOf(header: Diag): bigint | undefined {
  if (header.kind !== "map") return undefined;
  const shape = header.entries.find(([key]) => key.kind === "uint" && key.value === SHAPE)?.[1];
  return shape?.kind === "uint" ? shape.value : undefined;
}
