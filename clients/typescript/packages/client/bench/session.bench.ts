/**
 * Benchmarks of the session without I/O, run with `pnpm run bench`: a message of 10000 CREDITs
 * on a call stream opened first, read and its outputs polled, the path every
 * `connection/receive/*` bench reaches through `ClientSession.pollOutput`, checked after the run
 * to have handed all of them on; the same message on a call its RESULT finished, so every frame is
 * ignored as one on a stream no longer open (spec 6.1), checked to hand on none
 * (`session/receive/closed`); and a message of 10000 CREDITs followed by 10000 PINGs, whose
 * PONGs are polled ahead of the frames.
 * `session/receive/welcome-user` reads a WELCOME with a 255-byte user ID on each new session
 * and checks that every session became established.
 * `session/open/burst` opens 1000 call streams with CALL and polls the CALLs out;
 * `session/open/withdrawn` opens as many and takes each CALL back with `ClientSession.withdraw`
 * before polling, as an abort before the CALL left does; `session/open/withdrawn-held` opens
 * client-stream calls instead and sends an ITEM on each before taking its CALL back, so polling
 * drops the ITEMs held behind the CALLs. `session/open/held` opens 1000 client-stream calls and
 * sends an ITEM on each before polling, so each ITEM waits on its stream until the CALL leaves,
 * takes the stream's ID and queues the ITEM.
 * `session/send/classes` reads one message of 1000 server CALLs, built once, then queues 1000 each
 * of CALL, NOTIFY and the RESULT that answers each server call, interleaved, and polls them out by
 * their spec 6.6 class; a RESULT goes only on an open server call (spec 6.1).
 * `session/end/peer-close` and `session/end/transport-lost` establish a session, queue 1000 CALLs
 * and end it with a CLOSE from the server or a lost transport before any CALL leaves, so the
 * ending drops them all; compare them with `session/open/burst`, which polls as many out.
 * `session/end/peer-close-pongs` reads one message of 10000 PINGs and the server's CLOSE, so the
 * ending drops the 10000 PONGs they queued.
 * `session/receive/server-lanes` establishes a session with `lanes` granted and reads one message
 * that opens all 16 server lanes and carries 1000 NOTIFYs spread over them, so each LANE_OPEN goes
 * through the lane checks of spec 9.2; it checks after the run that every frame was handed on.
 * `session/send/dgram-bind` establishes a session with `datagrams` granted, binds 256 datagram keys
 * with DGRAM_BIND and polls them out, so each `send` checks its key against those bound, then tries
 * 1000 more, each for a key already bound, so each is refused with `invalid_value`; it checks after
 * the run that every one was refused.
 * `session/send/datagram` establishes a session with `datagrams` granted and `max_dgram` 1100, then
 * queues 1000 DATAGRAMs exactly at the limit and polls them out, and tries 1000 one byte over, so
 * each `send` measures the datagram as a WebTransport payload (spec 11.4); it checks after the run
 * that all 1000 below were sent and all 1000 over were refused.
 * `session/open/lanes` establishes a session with `lanes` granted, opens all 16 client lanes and
 * polls their LANE_OPENs out, so each `open` checks its lane against those the client holds, then
 * tries 1000 more LANE_OPENs, each for a lane already held, so each is refused with `invalid_value`
 * after its lane is checked against all 16; it checks after the run that every one was refused.
 *
 * `session/receive/items` reads one message of 1000 one-byte ITEMs on a server-stream call opened
 * first, so each ITEM is taken off the stream's receive window (spec 6.4), then sends the CREDIT of
 * 1000 that grants them back; it checks after the run that every ITEM was handed on and that the
 * session is still open.
 *
 * `session/send/credit` opens a client-stream call on a session whose WELCOME gives a send window
 * of 65536, then sends 1000 ITEMs of 64 bytes, each after a read of `ClientSession.sendWindow`
 * as a producer does, and one ITEM of 2000 bytes without that read, which `send` refuses with
 * `no_credit` (spec 6.4), then reads the server's CREDIT of 64000 and polls the outputs; it checks
 * after the run that each run refused exactly one ITEM, that the window is back at 65536 and that
 * the session is open. `session/receive/credit` reads one message of 10000 CREDITs of 1 on such a
 * call, each raising its send window, then sends ten ITEMs of 1000 bytes and polls them out, so the
 * window returns to 65536; it checks after the run that all 10000 CREDITs were handed on, the
 * window is back and the session is open.
 *
 * `session/send/ordered` opens 1000 client-stream calls, polls their CALLs out, then queues an ITEM
 * and an END on each and polls them out, so the END of each stream waits behind its ITEM in the
 * stream's order (spec 8.9); it checks after the run that every stream's ITEM left before its END.
 * `session/send/cancel-dropped` queues the same ITEM and END, then a CANCEL on each stream, which
 * drops both (spec 6.3): it checks after the run that one frame per stream left, each a CANCEL.
 * `session/poll/backpressure` queues 1000 each of ITEM, NOTIFY and CALL and a CANCEL on 1000 other
 * streams, and polls with `backpressure`, so only the CANCELs (class 2) come out; it checks after the
 * run that each stream's CANCEL left, that the other 3000 frames wait (`queuedBulk`) and that a
 * poll without `backpressure` then hands out all of them.
 * `session/send/discard` reads a server-stream CALL on each of 1000 streams, queues an ITEM on each,
 * discards the stream's waiting frames with `ClientSession.discard` and queues the ERROR a callee
 * answers with, then polls with `backpressure`: it checks after the run that each stream's ERROR
 * left alone, that the 1000 ITEMs no longer count as waiting (`queuedBulk`) and that polling
 * without `backpressure` then sends nothing.
 * *
 * They run from source under Vite's module runner, so the timings include its export getters (see
 * `data.bench.ts`). Use them to compare one branch with another on the same machine.
 *
 * No session is shared between benches. A bench that leaves calls open nobody answers
 * (`session/open/burst`, `session/open/held`, `session/send/classes`) builds its session before
 * each sample, outside the timed function; the others reuse one session that every sample returns
 * to its starting state, or build one inside the sample. Each bench checks after its run, through
 * `ClientSession.openCalls`, how many calls the session of its last sample holds, so a count that
 * grows with the number of samples fails the run. `pnpm run bench:check` takes three samples of
 * every bench without warmup and does not measure: it exists for those checks, and CI runs it.
 */
import { test } from "vitest";
import { EncodeError, type SessionOptions } from "../src/index.js";
import { ClientSession, type Frame, type StreamHandle } from "../src/wire/index.js";
import { concat, framesOnStreams, message, welcome } from "../test/support.js";
import { RUN } from "./options.js";

const WELCOME = message(welcome({ hb: 600_000n, idle: 6_000_000n }));
const SERVER_CALLS_WELCOME = message(welcome({ caps: ["server-calls"], hb: 600_000n, idle: 6_000_000n }));
const STREAMS_SERVER_CALLS_WELCOME = message(
  welcome({ caps: ["server-calls", "streams"], hb: 600_000n, idle: 6_000_000n }),
);

function established(options: SessionOptions = {}, welcomed: Uint8Array = WELCOME): ClientSession {
  const session = new ClientSession(options, 0);
  session.handleInput({ kind: "open" }, 0);
  session.handleInput({ kind: "message", data: welcomed }, 0);
  while (session.pollOutput() !== undefined);
  return session;
}

const CREDITS = Array.from({ length: 10_000 }, () => message({ type: "CREDIT", credit: 1n }, 2));
const BURST = concat(CREDITS);
const PINGS = Array.from({ length: 10_000 }, () => message({ type: "PING", data: new Uint8Array(0) }));
const BURST_THEN_PINGS = concat([...CREDITS, ...PINGS]);
const OPENED = 1_000;
const CALL: Frame = { type: "CALL", method: "chat/confirm", shape: 0n, data: new Uint8Array([0x80]) };

function calling(): ClientSession {
  const session = established();
  session.open(CALL, 0);
  while (session.pollOutput() !== undefined);
  return session;
}

/** Reads `data` into `target` and polls every output, returning how many frames were handed on. */
function handedOn(target: ClientSession, data: Uint8Array): number {
  target.handleInput({ kind: "message", data }, 1);
  let frames = 0;
  for (let output = target.pollOutput(); output !== undefined; output = target.pollOutput()) {
    if (output.kind === "frame") frames++;
  }
  return frames;
}

function checkOpenCalls(target: ClientSession, expected: number): void {
  if (target.openCalls !== expected) throw new Error(`${target.openCalls} calls open after the run, not ${expected}`);
}

test("session/receive/welcome-user", async ({ bench }) => {
  const welcomed = message(welcome({ user: "x".repeat(255) }));
  let attempts = 0;
  let accepted = 0;
  await bench("session/receive/welcome-user", () => {
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "open" }, 0);
    while (session.pollOutput() !== undefined);
    session.handleInput({ kind: "message", data: welcomed }, 1);
    attempts++;
    if (session.welcome !== undefined) accepted++;
  }).run(RUN);
  if (attempts === 0 || accepted !== attempts) throw new Error(`${accepted} of ${attempts} sessions established`);
});

test("session/receive/burst", async ({ bench }) => {
  const session = calling();
  let frames = 0;
  await bench("session/receive/burst", () => {
    frames = handedOn(session, BURST);
  }).run(RUN);
  if (frames !== CREDITS.length) throw new Error(`${frames} frames handed on, not ${CREDITS.length}`);
  checkOpenCalls(session, 1);
});

test("session/receive/closed", async ({ bench }) => {
  const finished = calling();
  finished.handleInput({ kind: "message", data: message({ type: "RESULT", data: new Uint8Array([0xf5]) }, 2) }, 1);
  while (finished.pollOutput() !== undefined);
  let frames = 0;
  await bench("session/receive/closed", () => {
    frames = handedOn(finished, BURST);
  }).run(RUN);
  if (frames !== 0) throw new Error(`${frames} frames handed on a finished call, not 0`);
  checkOpenCalls(finished, 0);
});

test("session/receive/burst-then-pings", async ({ bench }) => {
  const session = calling();
  await bench("session/receive/burst-then-pings", () => {
    session.handleInput({ kind: "message", data: BURST_THEN_PINGS }, 1);
    while (session.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(session, 1);
});

test("session/open/burst", async ({ bench }) => {
  let session = established();
  await bench(
    "session/open/burst",
    {
      beforeEach: () => {
        session = established();
      },
    },
    () => {
      for (let index = 0; index < OPENED; index++) session.open(CALL, 1);
      while (session.pollOutput() !== undefined);
    },
  ).run(RUN);
  checkOpenCalls(session, OPENED);
});

test("session/open/withdrawn", async ({ bench }) => {
  const session = established();
  await bench("session/open/withdrawn", () => {
    for (let index = 0; index < OPENED; index++) session.withdraw(session.open(CALL, 1));
    while (session.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(session, 0);
});

const ITEM: Frame = { type: "ITEM", data: new Uint8Array([0x80]) };
const UPLOAD: Frame = { ...CALL, shape: 2n } as Frame;

test("session/open/withdrawn-held", async ({ bench }) => {
  const session = established();
  await bench("session/open/withdrawn-held", () => {
    for (let index = 0; index < OPENED; index++) {
      const stream = session.open(UPLOAD, 1);
      session.send(stream, ITEM, 1);
      session.withdraw(stream);
    }
    while (session.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(session, 0);
});

test("session/open/held", async ({ bench }) => {
  let session = established();
  await bench(
    "session/open/held",
    {
      beforeEach: () => {
        session = established();
      },
    },
    () => {
      for (let index = 0; index < OPENED; index++) session.send(session.open(UPLOAD, 1), ITEM, 1);
      while (session.pollOutput() !== undefined);
    },
  ).run(RUN);
  checkOpenCalls(session, OPENED);
});

const NOTIFY: Frame = { type: "NOTIFY", method: "chat/typing", data: new Uint8Array([0x80]) };
const RESULT: Frame = { type: "RESULT", data: new Uint8Array([0x80]) };

const SERVER_CALLS = concat(Array.from({ length: OPENED }, (_, index) => message(CALL, 2 * index + 1)));

test("session/send/classes", async ({ bench }) => {
  const serve = (): ClientSession => established({ caps: ["server-calls"] }, SERVER_CALLS_WELCOME);
  let serving = serve();
  await bench(
    "session/send/classes",
    {
      beforeEach: () => {
        serving = serve();
      },
    },
    () => {
      serving.handleInput({ kind: "message", data: SERVER_CALLS }, 1);
      for (let index = 0; index < OPENED; index++) {
        serving.open(CALL, 1);
        serving.send(0, NOTIFY, 1);
        serving.send(2 * index + 1, RESULT, 1);
      }
      while (serving.pollOutput() !== undefined);
    },
  ).run(RUN);
  checkOpenCalls(serving, OPENED);
});

const PEER_CLOSE = message({ type: "CLOSE", code: 0n });

test("session/end/peer-close", async ({ bench }) => {
  let ending = established();
  await bench("session/end/peer-close", () => {
    ending = established();
    for (let index = 0; index < OPENED; index++) ending.open(CALL, 1);
    ending.handleInput({ kind: "message", data: PEER_CLOSE }, 1);
    while (ending.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(ending, 0);
});

test("session/end/transport-lost", async ({ bench }) => {
  let ending = established();
  await bench("session/end/transport-lost", () => {
    ending = established();
    for (let index = 0; index < OPENED; index++) ending.open(CALL, 1);
    ending.handleInput({ kind: "transport_closed", code: 1006 }, 1);
    while (ending.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(ending, 0);
});

const PINGS_THEN_CLOSE = concat([...PINGS, PEER_CLOSE]);

test("session/end/peer-close-pongs", async ({ bench }) => {
  let ending = established();
  await bench("session/end/peer-close-pongs", () => {
    ending = established();
    ending.handleInput({ kind: "message", data: PINGS_THEN_CLOSE }, 1);
    while (ending.pollOutput() !== undefined);
  }).run(RUN);
  checkOpenCalls(ending, 0);
});

const LANES = welcome({ hb: 600_000n, idle: 6_000_000n, caps: ["lanes"] });
const SERVER_LANES = concat([
  ...Array.from({ length: 16 }, (_, index) => message({ type: "LANE_OPEN", lane: BigInt(index + 1) }, 2 * index + 1)),
  ...Array.from({ length: OPENED }, (_, index) => message(NOTIFY, 2 * (index % 16) + 1)),
]);

test("session/receive/server-lanes", async ({ bench }) => {
  let handedOn = 0;
  let lanes = established();
  await bench("session/receive/server-lanes", () => {
    lanes = established({ caps: ["lanes"] }, message(LANES));
    lanes.handleInput({ kind: "message", data: SERVER_LANES }, 1);
    handedOn = 0;
    for (let output = lanes.pollOutput(); output !== undefined; output = lanes.pollOutput()) {
      if (output.kind === "frame") handedOn++;
    }
  }).run(RUN);
  if (handedOn !== 16 + OPENED) throw new Error(`${handedOn} frames handed on, not ${16 + OPENED}`);
  checkOpenCalls(lanes, 0);
});

test("session/open/lanes", async ({ bench }) => {
  let refused = 0;
  let lanes = established();
  await bench("session/open/lanes", () => {
    lanes = established({ caps: ["lanes"] }, message(LANES));
    for (let lane = 1n; lane <= 16n; lane++) lanes.open({ type: "LANE_OPEN", lane }, 1);
    while (lanes.pollOutput() !== undefined);
    refused = 0;
    for (let index = 0; index < OPENED; index++) {
      try {
        lanes.open({ type: "LANE_OPEN", lane: BigInt((index % 16) + 1) }, 1);
      } catch {
        refused++;
      }
    }
  }).run(RUN);
  if (refused !== OPENED) throw new Error(`${refused} LANE_OPENs refused, not ${OPENED}`);
  checkOpenCalls(lanes, 0);
});

const DATAGRAMS = welcome({ hb: 600_000n, idle: 6_000_000n, caps: ["datagrams"] });
const BINDS: Frame[] = Array.from({ length: 256 }, (_, key) => ({ type: "DGRAM_BIND", key: BigInt(key), name: "pos" }));

test("session/send/dgram-bind", async ({ bench }) => {
  let refused = 0;
  let datagrams = established();
  await bench("session/send/dgram-bind", () => {
    datagrams = established({ caps: ["datagrams"] }, message(DATAGRAMS));
    for (const bind of BINDS) datagrams.send(0, bind, 1);
    while (datagrams.pollOutput() !== undefined);
    refused = 0;
    for (let index = 0; index < OPENED; index++) {
      try {
        datagrams.send(0, BINDS[index % BINDS.length] as Frame, 1);
      } catch {
        refused++;
      }
    }
  }).run(RUN);
  if (refused !== OPENED) throw new Error(`${refused} DGRAM_BINDs refused, not ${OPENED}`);
  checkOpenCalls(datagrams, 0);
});

const DGRAM_LIMITED = welcome({ hb: 600_000n, idle: 6_000_000n, caps: ["datagrams"] });
const AT_LIMIT: Frame = { type: "DATAGRAM", key: 1n, seq: 1n, data: new Uint8Array(1097) };
const OVER_LIMIT: Frame = { type: "DATAGRAM", key: 1n, seq: 1n, data: new Uint8Array(1098) };

test("session/send/datagram", async ({ bench }) => {
  let sent = 0;
  let refused = 0;
  let datagrams = established();
  await bench("session/send/datagram", () => {
    datagrams = established({ caps: ["datagrams"] }, message(DGRAM_LIMITED));
    for (let index = 0; index < OPENED; index++) datagrams.send(0, AT_LIMIT, 1);
    sent = 0;
    for (let output = datagrams.pollOutput(); output !== undefined; output = datagrams.pollOutput()) {
      if (output.kind === "transmit") sent++;
    }
    refused = 0;
    for (let index = 0; index < OPENED; index++) {
      try {
        datagrams.send(0, OVER_LIMIT, 1);
      } catch {
        refused++;
      }
    }
  }).run(RUN);
  if (sent < OPENED || refused !== OPENED) throw new Error(`${sent} transmits, ${refused} refused, not ${OPENED} each`);
  checkOpenCalls(datagrams, 0);
});

const STREAMS_WELCOME = message(welcome({ caps: ["streams"], hb: 600_000n, idle: 6_000_000n }));
const ITEMS = 1_000;
const ITEM_BURST = concat(Array.from({ length: ITEMS }, () => message({ type: "ITEM", data: new Uint8Array([1]) }, 2)));

test("session/receive/items", async ({ bench }) => {
  const streaming = established({ caps: ["streams"] }, STREAMS_WELCOME);
  const stream = streaming.open({ ...CALL, shape: 1n } as Frame, 0);
  while (streaming.pollOutput() !== undefined);
  let frames = 0;
  await bench("session/receive/items", () => {
    frames = handedOn(streaming, ITEM_BURST);
    streaming.send(stream, { type: "CREDIT", credit: BigInt(ITEMS) }, 1);
    while (streaming.pollOutput() !== undefined);
  }).run(RUN);
  if (frames !== ITEMS || streaming.ended) throw new Error(`${frames} ITEMs handed on, ended ${streaming.ended}`);
  checkOpenCalls(streaming, 1);
});

const TIGHT_WELCOME = message(
  welcome({
    hb: 600_000n,
    idle: 6_000_000n,
    limits: { ...welcome().limits, window: 65_536n, maxFrame: 65_536n },
  }),
);
const SEND_WINDOW = 65_536;
const ITEM_64: Frame = { type: "ITEM", data: new Uint8Array(64) };
const ITEM_1000: Frame = { type: "ITEM", data: new Uint8Array(1000) };
const ITEM_2000: Frame = { type: "ITEM", data: new Uint8Array(2000) };
const CREDIT_64000 = message({ type: "CREDIT", credit: 64_000n }, 2);

function uploading(): { session: ClientSession; stream: StreamHandle } {
  const session = established({}, TIGHT_WELCOME);
  const stream = session.open(UPLOAD, 0);
  while (session.pollOutput() !== undefined);
  return { session, stream };
}

test("session/send/credit", async ({ bench }) => {
  const { session: uploader, stream } = uploading();
  let refused = 0;
  let runs = 0;
  await bench("session/send/credit", () => {
    runs++;
    for (let index = 0; index < ITEMS; index++) {
      if (uploader.sendWindow(stream) === undefined) throw new Error("no send window");
      uploader.send(stream, ITEM_64, 1);
    }
    try {
      uploader.send(stream, ITEM_2000, 1);
    } catch (error) {
      if (!(error instanceof EncodeError && error.kind === "no_credit")) throw error;
      refused++;
    }
    handedOn(uploader, CREDIT_64000);
  }).run(RUN);
  const left = uploader.sendWindow(stream);
  if (refused !== runs || left !== SEND_WINDOW || uploader.ended) {
    throw new Error(`${refused} refused in ${runs} runs, window ${left}, ended ${uploader.ended}`);
  }
  checkOpenCalls(uploader, 1);
});

test("session/receive/credit", async ({ bench }) => {
  const { session: uploader, stream } = uploading();
  let frames = 0;
  await bench("session/receive/credit", () => {
    frames = handedOn(uploader, BURST);
    for (let index = 0; index < 10; index++) uploader.send(stream, ITEM_1000, 1);
    while (uploader.pollOutput() !== undefined);
  }).run(RUN);
  const left = uploader.sendWindow(stream);
  if (frames !== CREDITS.length || left !== SEND_WINDOW || uploader.ended) {
    throw new Error(`${frames} CREDITs handed on, window ${left}, ended ${uploader.ended}`);
  }
  checkOpenCalls(uploader, 1);
});

const END: Frame = { type: "END" };
const CANCEL: Frame = { type: "CANCEL" };

function transmitted(from: ClientSession, backpressure = false): Uint8Array[] {
  const out: Uint8Array[] = [];
  const options = { backpressure };
  for (let output = from.pollOutput(options); output !== undefined; output = from.pollOutput(options)) {
    if (output.kind === "transmit") out.push(output.data);
  }
  return out;
}

function uploads(from: ClientSession, count: number): StreamHandle[] {
  const streams = Array.from({ length: count }, () => from.open(UPLOAD, 1));
  while (from.pollOutput() !== undefined);
  return streams;
}

test("session/send/ordered", async ({ bench }) => {
  let out: Uint8Array[] = [];
  let sending = established();
  await bench("session/send/ordered", () => {
    sending = established();
    for (const stream of uploads(sending, OPENED)) {
      sending.send(stream, ITEM, 1);
      sending.send(stream, END, 1);
    }
    out = transmitted(sending);
  }).run(RUN);
  const seen = new Map<number, string[]>();
  for (const data of out) {
    for (const { stream, frame } of framesOnStreams(data)) seen.set(stream, [...(seen.get(stream) ?? []), frame.type]);
  }
  const ordered = [...seen.values()].filter((types) => types.join() === "ITEM,END");
  if (seen.size !== OPENED || ordered.length !== OPENED) {
    throw new Error(`${ordered.length} of ${seen.size} streams sent ITEM then END, not ${OPENED}`);
  }
  checkOpenCalls(sending, OPENED);
});

test("session/send/cancel-dropped", async ({ bench }) => {
  let out: Uint8Array[] = [];
  let sending = established();
  await bench("session/send/cancel-dropped", () => {
    sending = established();
    for (const stream of uploads(sending, OPENED)) {
      sending.send(stream, ITEM, 1);
      sending.send(stream, END, 1);
      sending.send(stream, CANCEL, 1);
    }
    out = transmitted(sending);
  }).run(RUN);
  const frames = out.flatMap((data) => framesOnStreams(data));
  const streams = new Set(frames.map(({ stream }) => stream));
  if (frames.length !== OPENED || streams.size !== OPENED || frames.some(({ frame }) => frame.type !== "CANCEL")) {
    throw new Error(`${frames.length} frames on ${streams.size} streams left, not ${OPENED} CANCELs`);
  }
  checkOpenCalls(sending, OPENED);
});

test("session/poll/backpressure", async ({ bench }) => {
  let urgent: Uint8Array[] = [];
  let waiting = false;
  let last = established();
  const queue = (): ClientSession => {
    const holding = established();
    const [sending, cancelling] = [uploads(holding, OPENED), uploads(holding, OPENED)];
    for (const [index, stream] of sending.entries()) {
      holding.send(stream, ITEM, 1);
      holding.send(0, NOTIFY, 1);
      holding.open(CALL, 1);
      holding.send(cancelling[index] as StreamHandle, CANCEL, 1);
    }
    return holding;
  };
  await bench("session/poll/backpressure", () => {
    last = queue();
    urgent = transmitted(last, true);
    waiting = last.queuedBulk;
  }).run(RUN);
  checkOpenCalls(last, 2 * OPENED);
  const held = queue();
  const first = transmitted(held, true);
  const rest = transmitted(held);
  const cancels = first.flatMap((data) => framesOnStreams(data)).filter(({ frame }) => frame.type === "CANCEL");
  if (urgent.length !== OPENED || first.length !== OPENED || cancels.length !== OPENED || !waiting) {
    throw new Error(`${urgent.length} frames under backpressure, ${cancels.length} CANCELs, waiting ${waiting}`);
  }
  if (rest.length !== 3 * OPENED) throw new Error(`${rest.length} frames waited, not ${3 * OPENED}`);
});

const ERROR: Frame = { type: "ERROR", code: 1n, msg: "cancelled", data: new Uint8Array(0) };
const SERVER_STREAM_CALL: Frame = { ...CALL, shape: 1n } as Frame;

test("session/send/discard", async ({ bench }) => {
  const queue = (): ClientSession => {
    const serving = established({ caps: ["server-calls", "streams"] }, STREAMS_SERVER_CALLS_WELCOME);
    const calls = Array.from({ length: OPENED }, (_, index) => message(SERVER_STREAM_CALL, 1 + 2 * index));
    serving.handleInput({ kind: "message", data: concat(calls) }, 1);
    while (serving.pollOutput() !== undefined);
    for (let index = 0; index < OPENED; index++) {
      const stream = 1 + 2 * index;
      serving.send(stream, ITEM, 1);
      serving.discard(stream);
      serving.send(stream, ERROR, 1);
    }
    return serving;
  };
  let first: Uint8Array[] = [];
  await bench("session/send/discard", () => {
    first = transmitted(queue(), true);
  }).run(RUN);
  const held = queue();
  const sent = transmitted(held, true);
  const bulk = held.queuedBulk;
  const rest = transmitted(held);
  const frames = sent.flatMap((data) => framesOnStreams(data));
  const left = new Set(frames.map(({ stream }) => stream));
  if (first.length !== OPENED || frames.length !== OPENED || left.size !== OPENED) {
    throw new Error(`${first.length} frames, ${frames.length} polled, ${left.size} streams, not ${OPENED}`);
  }
  if (frames.some(({ frame }) => frame.type !== "ERROR") || bulk || rest.length !== 0) {
    throw new Error(`a frame other than an ERROR left, bulk ${bulk}, ${rest.length} frames left after`);
  }
  checkOpenCalls(held, 0);
});

const BIDI_CALL: Frame = { ...CALL, shape: 3n } as Frame;

test("session/receive/forgotten", async ({ bench }) => {
  const forgotten = (): ClientSession => {
    const serving = established({ caps: ["server-calls", "streams"] }, STREAMS_SERVER_CALLS_WELCOME);
    const calls = Array.from({ length: OPENED }, (_, index) => message(BIDI_CALL, 1 + 2 * index));
    serving.handleInput({ kind: "message", data: concat(calls) }, 1);
    for (let index = 0; index < OPENED; index++) {
      const stream = 1 + 2 * index;
      serving.send(stream, { type: "END" }, 1);
      serving.forget(stream);
    }
    while (serving.pollOutput() !== undefined);
    return serving;
  };
  const late = concat(Array.from({ length: OPENED }, (_, index) => message(ITEM, 1 + 2 * index)));
  const received = (serving: ClientSession): number => {
    serving.handleInput({ kind: "message", data: late }, 2);
    let frames = 0;
    for (let output = serving.pollOutput(); output !== undefined; output = serving.pollOutput()) {
      if (output.kind === "frame" || output.kind === "ended") frames++;
    }
    return frames;
  };
  let delivered = 0;
  await bench("session/receive/forgotten", () => {
    delivered += received(forgotten());
  }).run(RUN);
  const checked = forgotten();
  const after = received(checked);
  if (delivered !== 0 || after !== 0 || checked.ended) {
    throw new Error(`${delivered} frames handed on in the run, ${after} after, ended ${checked.ended}`);
  }
  checkOpenCalls(checked, 0);
});
