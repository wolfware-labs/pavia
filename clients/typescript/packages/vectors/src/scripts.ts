import { type Diag, parse } from "./diag.js";

type Step = Record<string, unknown>;

/** A `send` step of a client script that {@link sendProblems} refuses: its index and the rule it breaks. */
export interface SendProblem {
  readonly step: number;
  readonly problem: string;
}

const CALL = 16;
const ITEM = 17;
const END = 18;
const RESULT = 19;
const ERROR = 20;
const CANCEL = 21;
const CREDIT = 22;
const SHAPE = 5n;
const SERVER_STREAM = 1n;
const CLIENT_STREAM = 2n;
const BIDI_STREAM = 3n;

type Phase = "open" | "ended" | "done";

/**
 * A frame a client sends on an open stream: the CALL shapes (header key 5) that allow it, the phases of the
 * stream it may follow, the phase it moves the stream to, and whether it goes only once.
 */
interface Send {
  readonly name: string;
  readonly opener: string;
  readonly shapes?: readonly bigint[];
  readonly from: readonly Phase[];
  readonly to?: Phase;
  readonly once: boolean;
}

const UPLOADS = [CLIENT_STREAM, BIDI_STREAM];
const DOWNLOADS = [SERVER_STREAM, BIDI_STREAM];
const UPLOAD_CALL = "client-stream or bidi CALL send";
const DOWNLOAD_CALL = "server-stream or bidi CALL send";

/** The frames a client sends on its own (even) stream after its CALL; the Rust suite holds the same table. */
const CLIENT_SENDS = new Map<number, Send>([
  [ITEM, { name: "an ITEM", opener: UPLOAD_CALL, shapes: UPLOADS, from: ["open"], once: false }],
  [END, { name: "an END", opener: UPLOAD_CALL, shapes: UPLOADS, from: ["open"], to: "ended", once: true }],
  [CANCEL, { name: "a CANCEL", opener: "CALL send", from: ["open", "ended"], to: "done", once: true }],
  [CREDIT, { name: "a CREDIT", opener: DOWNLOAD_CALL, shapes: DOWNLOADS, from: ["open", "ended"], once: false }],
]);

/** The frames a client sends on a server (odd) stream after the server's CALL. */
const ANSWERS = new Map<number, Send>([
  [RESULT, { name: "a RESULT", opener: "CALL expected on it", from: ["open"], to: "done", once: true }],
  [ERROR, { name: "an ERROR", opener: "CALL expected on it", from: ["open"], to: "done", once: true }],
]);

/**
 * The server's frames that end a client's call on its stream, each with the CALL shapes it ends (all when
 * none are named): after them the client sends nothing more there. A bidi callee's END leaves CREDIT open.
 */
const ENDINGS = new Map<number, { readonly name: string; readonly shapes?: readonly bigint[] }>([
  [RESULT, { name: "the server's RESULT" }],
  [ERROR, { name: "the server's ERROR" }],
  [END, { name: "the server's END", shapes: [SERVER_STREAM] }],
]);

interface Stream {
  readonly shape: bigint | undefined;
  phase: Phase;
  after: string;
}

interface Transport {
  readonly streams: Map<number, Stream>;
  nextCall: number;
  highestServer: number;
}

/**
 * The `send` steps of a client script that break the client's send rule, per stream of a transport: a `send`
 * of CALL opens the next even stream, 2 and then 2 above the last, as the client numbers them (spec 6.1 asks
 * only for rising even IDs); then come ITEMs and at most one END on a client or bidirectional stream, and
 * CREDIT on a server or bidirectional stream (spec 6.4, 8.3); CANCEL may follow END. Nothing follows CANCEL,
 * nor an `expect` of the server's RESULT or ERROR, or of its END on a server stream. An `expect` of CALL opens
 * a server stream only above every server stream before it, and the client answers it with one RESULT or
 * ERROR. A CALL, END, CANCEL, RESULT or ERROR with `repeat` above 1 is sent twice. `close_transport` ends the
 * calls still open and starts the numbering again.
 */
export function sendProblems(steps: readonly Step[]): SendProblem[] {
  const transport: Transport = { streams: new Map(), nextCall: 2, highestServer: 0 };
  const problems: SendProblem[] = [];
  steps.forEach((step, i) => {
    const [verb, body] = Object.entries(step)[0] as [string, Step];
    if (verb === "close_transport") {
      transport.streams.clear();
      transport.nextCall = 2;
      transport.highestServer = 0;
      return;
    }
    const stream = body.stream;
    if (typeof stream !== "number" || stream === 0) return;
    if (verb === "expect" && body.type === CALL && stream % 2 === 1 && stream > transport.highestServer) {
      transport.highestServer = stream;
      transport.streams.set(stream, { shape: undefined, phase: "open", after: "" });
    }
    if (verb === "expect" && stream % 2 === 0) endCall(body, transport.streams.get(stream));
    if (verb !== "send") return;
    const problem = judge(body, stream, transport);
    if (problem !== undefined) problems.push({ step: i, problem });
  });
  return problems;
}

/** Why the `send` of `body` on `stream` breaks the send rule, if it does; moves the stream on as it allows. */
function judge(body: Step, stream: number, transport: Transport): string | undefined {
  const repeated = body.repeat !== undefined && body.repeat !== 1;
  if (body.type === CALL) {
    if (stream !== transport.nextCall) {
      return `a CALL send opens stream ${stream}, not the next client stream ${transport.nextCall}`;
    }
    transport.nextCall += 2;
    const shape = typeof body.header === "string" ? shapeOf(parse(body.header)) : undefined;
    transport.streams.set(stream, { shape, phase: "open", after: "a CALL send" });
    return repeated ? `a CALL send on stream ${stream} is repeated: the client sends it once` : undefined;
  }
  const send = (stream % 2 === 0 ? CLIENT_SENDS : ANSWERS).get(body.type as number);
  if (send === undefined) return `a client sends no frame type ${String(body.type)} on stream ${stream}`;
  const where = `${send.name} send on stream ${stream}`;
  const open = transport.streams.get(stream);
  const shaped = send.shapes === undefined || (open?.shape !== undefined && send.shapes.includes(open.shape));
  if (open === undefined || !shaped) return `${where} follows no ${send.opener}`;
  if (!send.from.includes(open.phase)) return `${where} comes after ${open.after}`;
  if (send.to !== undefined) {
    open.phase = send.to;
    open.after = `${send.name} send`;
  }
  return send.once && repeated ? `${where} is repeated: the client sends it once` : undefined;
}

/** Moves the client's call `open` to done when the `expect` of `body` is the server's frame that ends it. */
function endCall(body: Step, open: Stream | undefined): void {
  const ending = ENDINGS.get(body.type as number);
  if (open === undefined || ending === undefined || open.phase === "done") return;
  if (ending.shapes !== undefined && (open.shape === undefined || !ending.shapes.includes(open.shape))) return;
  open.phase = "done";
  open.after = ending.name;
}

function shapeOf(header: Diag): bigint | undefined {
  if (header.kind !== "map") return undefined;
  const shape = header.entries.find(([key]) => key.kind === "uint" && key.value === SHAPE)?.[1];
  return shape?.kind === "uint" ? shape.value : undefined;
}
