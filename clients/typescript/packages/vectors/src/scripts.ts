type Step = Record<string, unknown>;

const CALL = 16;
const RESULT = 19;
const ERROR = 20;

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
