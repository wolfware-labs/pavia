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

/**
 * The two halves of a call: the client's request items, open on a client or bidirectional stream until its
 * END, and the server's answer, open until its END on a server or bidirectional stream, its RESULT on a unary
 * call or a client stream, or its ERROR. The call is done when both have ended.
 */
type Half = "client" | "server";

const BOTH: readonly Half[] = ["client", "server"];

/**
 * A frame a client sends on an open stream: the CALL shapes (header key 5) that allow it, what must still be
 * open for it (its client half, or the call), the halves it ends, and whether it goes only once.
 */
interface Send {
  readonly name: string;
  readonly opener: string;
  readonly shapes?: readonly bigint[];
  readonly needs: Half | "call";
  readonly ends: readonly Half[];
  readonly once: boolean;
}

const UNARY = 0n;
const UPLOADS = [CLIENT_STREAM, BIDI_STREAM];
const DOWNLOADS = [SERVER_STREAM, BIDI_STREAM];
const UPLOAD_CALL = "client-stream or bidi CALL send";
const DOWNLOAD_CALL = "server-stream or bidi CALL send";

/** The frames a client sends on its own (even) stream after its CALL; the Rust suite holds the same tables. */
const CLIENT_SENDS = new Map<number, Send>([
  [ITEM, { name: "an ITEM", opener: UPLOAD_CALL, shapes: UPLOADS, needs: "client", ends: [], once: false }],
  [END, { name: "an END", opener: UPLOAD_CALL, shapes: UPLOADS, needs: "client", ends: ["client"], once: true }],
  [CANCEL, { name: "a CANCEL", opener: "CALL send", needs: "call", ends: BOTH, once: true }],
  [CREDIT, { name: "a CREDIT", opener: DOWNLOAD_CALL, shapes: DOWNLOADS, needs: "call", ends: [], once: false }],
]);

const EXPECTED_CALL = "CALL expected on it";
const EXPECTED_DOWNLOAD = "server-stream or bidi CALL expected on it";
const EXPECTED_UPLOAD = "client-stream or bidi CALL expected on it";

/**
 * The frames a client sends on a server (odd) stream after the server's CALL, where it is the callee: its ITEMs
 * and END on a server or bidirectional stream, its CREDIT where the server's ITEMs come (client-stream and
 * bidirectional), its RESULT on a unary call or a client stream, and its ERROR on any call. Its own half of
 * the call is the `client` half here, the server's request items the `server` half.
 */
const ANSWERS = new Map<number, Send>([
  [ITEM, { name: "an ITEM", opener: EXPECTED_DOWNLOAD, shapes: DOWNLOADS, needs: "client", ends: [], once: false }],
  [
    END,
    { name: "an END", opener: EXPECTED_DOWNLOAD, shapes: DOWNLOADS, needs: "client", ends: ["client"], once: true },
  ],
  [CREDIT, { name: "a CREDIT", opener: EXPECTED_UPLOAD, shapes: UPLOADS, needs: "call", ends: [], once: false }],
  [
    RESULT,
    { name: "a RESULT", opener: EXPECTED_CALL, shapes: [UNARY, CLIENT_STREAM], needs: "call", ends: BOTH, once: true },
  ],
  [ERROR, { name: "an ERROR", opener: EXPECTED_CALL, needs: "call", ends: BOTH, once: true }],
]);

interface Ending {
  readonly name: string;
  readonly shapes?: readonly bigint[];
  readonly ends: readonly Half[];
}

/**
 * The server's frames on a client's stream that end halves of its call, each with the CALL shapes it does so
 * on (all when none are named): RESULT answers a unary call or a client stream, END a server or bidirectional
 * stream, and ERROR any call.
 */
const ENDINGS = new Map<number, Ending>([
  [RESULT, { name: "the server's RESULT", shapes: [UNARY, CLIENT_STREAM], ends: BOTH }],
  [ERROR, { name: "the server's ERROR", ends: BOTH }],
  [END, { name: "the server's END", shapes: DOWNLOADS, ends: ["server"] }],
]);

/** A call on a stream: its shape, the halves still open, what ended each half, and what ended one last. */
interface Stream {
  readonly shape: bigint | undefined;
  readonly open: Set<Half>;
  readonly endedBy: Map<Half, string>;
  last: string;
}

interface Transport {
  readonly streams: Map<number, Stream>;
  nextCall: number;
  highestServer: number;
}

/**
 * A call the server made with `shape`, which the client answers: its own half is open, and the server's request
 * half too when the server sends items (client-stream and bidirectional).
 */
function answering(shape: bigint): Stream {
  const halves: Half[] = UPLOADS.includes(shape) ? [...BOTH] : ["client"];
  return { shape, open: new Set(halves), endedBy: new Map(), last: "" };
}

/** A call opened with `shape`: a client half only when the client sends items on it. */
function opened(shape: bigint | undefined): Stream {
  const halves: Half[] = shape !== undefined && UPLOADS.includes(shape) ? [...BOTH] : ["server"];
  return { shape, open: new Set(halves), endedBy: new Map(), last: "" };
}

/** Ends the `halves` of `call` still open, by `what`. */
function end(call: Stream, halves: readonly Half[], what: string): void {
  for (const half of halves) {
    if (!call.open.delete(half)) continue;
    call.endedBy.set(half, what);
    call.last = what;
  }
}

/**
 * The `send` steps of a client script that break the client's send rule, per stream of a transport: a `send` of
 * CALL opens the next even stream, 2 and then 2 above the last, as the client numbers them (spec 6.1 asks only
 * for rising even IDs). Each call has a server half and, on a client or bidirectional stream, a client half:
 * ITEMs and at most one END go while the client half is open, and END ends it (spec 8.3); the server's END ends
 * the server half of a server or bidirectional stream, and its RESULT on a unary call or a client stream, its
 * ERROR on any call, or the client's CANCEL, ends both. CREDIT (on a server or bidirectional stream, spec 6.4)
 * and CANCEL go while either half is open. An `expect` of CALL opens a server stream only above every server
 * stream before it, and the client answers it with one RESULT or ERROR. A CALL, END, CANCEL, RESULT or ERROR
 * with `repeat` above 1 is sent twice. `close_transport` ends the calls still open and starts the numbering
 * again.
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
      const header = typeof body.header === "string" ? parse(body.header) : undefined;
      transport.streams.set(stream, answering((header && shapeOf(header)) ?? UNARY));
    }
    if (verb === "expect" && stream % 2 === 0) endCall(body, transport.streams.get(stream));
    if (verb === "expect" && stream % 2 === 1 && body.type === END) {
      const call = transport.streams.get(stream);
      if (call?.shape !== undefined && UPLOADS.includes(call.shape)) end(call, ["server"], "the server's END");
    }
    if (verb !== "send") return;
    const problem = judge(body, stream, transport);
    if (problem !== undefined) problems.push({ step: i, problem });
  });
  return problems;
}

/** Why the `send` of `body` on `stream` breaks the send rule, if it does; ends the halves it ends. */
function judge(body: Step, stream: number, transport: Transport): string | undefined {
  const repeated = body.repeat !== undefined && body.repeat !== 1;
  if (body.type === CALL) {
    if (stream !== transport.nextCall) {
      return `a CALL send opens stream ${stream}, not the next client stream ${transport.nextCall}`;
    }
    transport.nextCall += 2;
    const shape = typeof body.header === "string" ? shapeOf(parse(body.header)) : undefined;
    transport.streams.set(stream, opened(shape));
    return repeated ? `a CALL send on stream ${stream} is repeated: the client sends it once` : undefined;
  }
  const send = (stream % 2 === 0 ? CLIENT_SENDS : ANSWERS).get(body.type as number);
  if (send === undefined) return `a client sends no frame type ${String(body.type)} on stream ${stream}`;
  const where = `${send.name} send on stream ${stream}`;
  const call = transport.streams.get(stream);
  const shaped = send.shapes === undefined || (call?.shape !== undefined && send.shapes.includes(call.shape));
  if (call === undefined || !shaped) return `${where} follows no ${send.opener}`;
  const closed = endedFor(call, send.needs);
  if (closed !== undefined) return `${where} comes after ${closed}`;
  end(call, send.ends, `${send.name} send`);
  return send.once && repeated ? `${where} is repeated: the client sends it once` : undefined;
}

/** What ended what a send `needs` on `call`, if it has ended: its client half, or the whole call. */
function endedFor(call: Stream, needs: Half | "call"): string | undefined {
  if (needs !== "call") return call.open.has(needs) ? undefined : call.endedBy.get(needs);
  return call.open.size === 0 ? call.last : undefined;
}

/** Ends the halves of the client's `call` that the server's frame in the `expect` of `body` ends. */
function endCall(body: Step, call: Stream | undefined): void {
  const ending = ENDINGS.get(body.type as number);
  if (call === undefined || ending === undefined) return;
  if (ending.shapes !== undefined && (call.shape === undefined || !ending.shapes.includes(call.shape))) return;
  end(call, ending.ends, ending.name);
}

function shapeOf(header: Diag): bigint | undefined {
  if (header.kind !== "map") return undefined;
  const shape = header.entries.find(([key]) => key.kind === "uint" && key.value === SHAPE)?.[1];
  return shape?.kind === "uint" ? shape.value : undefined;
}
