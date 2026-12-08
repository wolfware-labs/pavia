import { type Diag, parse } from "./diag.js";

type Step = Record<string, unknown>;

const CALL = 16;
const RESULT = 19;
const ERROR = 20;
const ITEM = 17;
const END = 18;
const CANCEL = 21;
const CREDIT = 22;
const SHAPE = 5n;
const SERVER_STREAM = 1n;
const CLIENT_STREAM = 2n;
const BIDI_STREAM = 3n;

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
    const answer = (body.type === RESULT || body.type === ERROR) && sentOnce(body);
    if (verb === "send" && !(answer && called.delete(stream))) {
      stray.push(i);
    }
  });
  return stray;
}

/**
 * The indexes of the `send` steps of a client script that send CREDIT on a stream whose items do not come
 * back to the client: a client grants credit only where ITEMs come back to it (spec 6.4), so each CREDIT
 * `send` follows a `send` of CALL with shape 1 or 3 (header key 5) on the same stream, earlier on the
 * transport. `close_transport` ends the calls still open.
 */
export function strayCredits(steps: readonly Step[]): number[] {
  return strayOn(steps, [CREDIT], [SERVER_STREAM, BIDI_STREAM]);
}

/**
 * The indexes of the `send` steps of a client script that send ITEM or END on a stream that is not the
 * client's own request stream: a client sends ITEMs and END only for a client or bidirectional stream (spec
 * 8.3), so each one follows a `send` of CALL with shape 2 or 3 (header key 5) on the same stream, earlier on
 * the transport. `close_transport` ends the calls still open.
 */
export function strayItems(steps: readonly Step[]): number[] {
  return strayOn(steps, [ITEM, END], [CLIENT_STREAM, BIDI_STREAM]);
}

/**
 * The indexes of the `send` steps of a client script that send CALL, END or CANCEL with `repeat` above 1, or a
 * second END or CANCEL on one stream of the transport: a client sends each of them once for its call.
 * `close_transport` ends the calls still open.
 */
export function repeatedSends(steps: readonly Step[]): number[] {
  const sent = new Set<string>();
  const repeated: number[] = [];
  steps.forEach((step, i) => {
    const [verb, body] = Object.entries(step)[0] as [string, Step];
    if (verb === "close_transport") return sent.clear();
    if (verb !== "send" || ![CALL, END, CANCEL].includes(body.type as number)) return;
    const key = `${String(body.type)} ${String(body.stream)}`;
    const again = body.type !== CALL && sent.has(key);
    sent.add(key);
    if (again || !sentOnce(body)) repeated.push(i);
  });
  return repeated;
}

function sentOnce(body: Step): boolean {
  return body.repeat === undefined || body.repeat === 1;
}

function strayOn(steps: readonly Step[], wanted: readonly number[], shapes: readonly bigint[]): number[] {
  const open = new Set<number>();
  const stray: number[] = [];
  steps.forEach((step, i) => {
    const [verb, body] = Object.entries(step)[0] as [string, Step];
    if (verb === "close_transport") return open.clear();
    if (verb !== "send" || typeof body.stream !== "number") return;
    if (body.type === CALL && typeof body.header === "string") {
      const shape = shapeOf(parse(body.header));
      if (shape !== undefined && shapes.includes(shape)) open.add(body.stream);
    }
    if (typeof body.type === "number" && wanted.includes(body.type) && !open.has(body.stream)) stray.push(i);
  });
  return stray;
}

function shapeOf(header: Diag): bigint | undefined {
  if (header.kind !== "map") return undefined;
  const shape = header.entries.find(([key]) => key.kind === "uint" && key.value === SHAPE)?.[1];
  return shape?.kind === "uint" ? shape.value : undefined;
}
