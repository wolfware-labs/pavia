import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CloseCode, StatusCode, StatusError } from "../src/index.js";
import type { Json } from "./support.js";
import { type CallOutcome, clientCases, runClientScript } from "./conformance.js";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
});

describe("client scripts", () => {
  it("are found", () => {
    expect(clientCases().length).toBeGreaterThan(0);
  });

  for (const { id, c } of clientCases()) {
    it(id, async () => {
      await runClientScript(c);
    });
  }
});

const HELLO = { send: { stream: 0, type: 1, header: '{14: [1], 16: ["cbor"], 18: ["calls"], ...}', data: null } };
const LIMITS = "{40: 262144, 48: 100, 49: 1048576, 50: 256, 51: 1100}";

function welcome(hb = 15000, idle = 45000, caps = ["calls"]): Json {
  const granted = caps.map((cap) => `"${cap}"`).join(", ");
  const header = `{15: 1, 17: "cbor", 18: [${granted}], 19: "s_test", 21: ${LIMITS}, 22: ${hb}, 23: ${idle}}`;
  return { expect: { stream: 0, type: 2, header, data: null } };
}

const REFUSED_HEADER = `{15: 2, 17: "cbor", 18: ["calls"], 19: "s_test", 21: ${LIMITS}, 22: 15000, 23: 45000}`;
const REFUSED = { expect: { stream: 0, type: 2, header: REFUSED_HEADER, data: null } };

function script(steps: Json[]): Json {
  return { id: "self-test", spec: ["17.2"], note: "", binding: "ws", codec: "cbor", steps };
}

function byId(id: string): Json {
  const found = clientCases().find((x) => x.id.endsWith(`#${id}`));
  if (found === undefined) throw new Error(`no client script ${id}`);
  return found.c;
}

describe("calls in client scripts", () => {
  async function outcomes(id: string): Promise<CallOutcome[]> {
    const run = await runClientScript(byId(id));
    return Promise.all(run.calls.values());
  }

  function failed(outcome: CallOutcome | undefined): StatusError {
    expect(outcome?.ok).toBe(false);
    const error = (outcome as { error: unknown }).error;
    expect(error).toBeInstanceOf(StatusError);
    return error as StatusError;
  }

  it("resolve with the RESULT's value", async () => {
    const [call] = await outcomes("client-call-unary-result");
    expect(call).toEqual({ ok: true, value: { kind: "uint", value: 42n }, trailers: undefined });
  });

  it("reject an aborted call with CANCELLED, without nx, and free its stream", async () => {
    const [aborted, next] = await outcomes("client-call-abort");
    expect([failed(aborted).code, failed(aborted).nx]).toEqual([StatusCode.CANCELLED, false]);
    expect(next?.ok).toBe(true);
  });

  it("reject a call whose deadline passed with DEADLINE_EXCEEDED", async () => {
    const [call] = await outcomes("client-call-deadline");
    expect([failed(call).code, failed(call).nx]).toEqual([StatusCode.DEADLINE_EXCEEDED, false]);
  });

  it("expose an ERROR's code, message, detail and nx", async () => {
    const error = failed((await outcomes("client-call-error-detail"))[0]);
    const detail = { kind: "map", entries: [[{ kind: "text", value: "reason" }, { kind: "text", value: "banned" }]] };
    const fields = [error.code, error.message, error.detail, error.nx];
    expect(fields).toEqual([StatusCode.PERMISSION_DENIED, "denied", detail, true]);
  });

  it("complete an undecodable RESULT with INTERNAL and go on", async () => {
    const [bad, next] = await outcomes("client-call-undecodable-result");
    expect(failed(bad).code).toBe(StatusCode.INTERNAL);
    expect(next).toEqual({ ok: true, value: { kind: "uint", value: 1n }, trailers: undefined });
  });

  it("send json arguments and read a json RESULT with the json codec", async () => {
    const [call] = await outcomes("client-call-json");
    expect(call).toEqual({ ok: true, value: { kind: "uint", value: 42n }, trailers: undefined });
  });

  it("map an unknown status code to UNKNOWN", async () => {
    expect(failed((await outcomes("client-call-unknown-status"))[0]).code).toBe(StatusCode.UNKNOWN);
  });

  it("leave a server stream with break after the first item, keeping the item the loop took", async () => {
    const [stream] = await outcomes("client-server-stream-break");
    expect(stream).toEqual({ ok: true, value: [{ kind: "uint", value: 1n }], trailers: undefined });
  });
});

describe("outbound streams in client scripts", () => {
  const uint = (value: bigint) => ({ kind: "uint", value });

  async function run(id: string) {
    const ran = await runClientScript(byId(id));
    return { ran, outcome: await ran.calls.get(2) };
  }

  it("resolve a client stream with the RESULT, the iterable finished and not returned", async () => {
    const { ran, outcome } = await run("client-stream-result");
    expect(outcome).toEqual({ ok: true, value: uint(10n), trailers: undefined });
    expect(ran.feeds.get(2)?.returned).toBe(false);
  });

  it("return the iterable of a client stream the server answered early with ERROR", async () => {
    const { ran, outcome } = await run("client-stream-early-error");
    expect(outcome?.ok).toBe(false);
    expect((outcome as { error: StatusError }).error.code).toBe(StatusCode.PERMISSION_DENIED);
    expect(ran.feeds.get(2)?.returned).toBe(true);
  });

  it("read the items a bidirectional stream echoes", async () => {
    const { outcome } = await run("client-bidi-echo");
    expect(outcome).toEqual({ ok: true, value: [uint(1n), uint(2n)], trailers: undefined });
  });

  it("send a bidirectional stream's second item after the server's END and read the CREDIT for it", async () => {
    const { ran, outcome } = await run("client-bidi-credit-after-end");
    expect(outcome).toEqual({ ok: true, value: [], trailers: undefined });
    expect(ran.feeds.get(2)?.returned).toBe(false);
  });

  it("hold a client stream's second item until the server's CREDIT", async () => {
    const { outcome } = await run("client-stream-waits-for-credit");
    expect(outcome).toEqual({ ok: true, value: uint(2n), trailers: undefined });
  });
});

describe("server streams in client scripts", () => {
  const hello = { send: { stream: 0, type: 1, header: '{18: ["calls", "streams"], ...}', data: null } };
  const streams = welcome(15000, 45000, ["calls", "streams"]);
  const call = { send: { stream: 2, type: 16, header: '{2: "peer/count", 5: 1}', data: "[2]" } };
  const item = (n: number) => ({ expect: { stream: 2, type: 17, header: null, data: String(n) } });
  const uint = (value: bigint) => ({ kind: "uint", value });

  async function settledOutcome(steps: Json[], welcomed = streams): Promise<CallOutcome | undefined> {
    const run = await runClientScript(script([hello, welcomed, call, item(1), ...steps]));
    let outcome: CallOutcome | undefined;
    void run.calls.get(2)?.then((settled) => (outcome = settled));
    await vi.advanceTimersByTimeAsync(0);
    return outcome;
  }

  it("read a server stream to its END or ERROR after the items, with no CREDIT send after the last", async () => {
    const credit = { send: { stream: 2, type: 22, header: "{25: 1}", data: null } };
    const end = { expect: { stream: 2, type: 18, header: null, data: null } };
    const error = { expect: { stream: 2, type: 20, header: '{6: 13, 7: "no"}', data: null } };
    const quiet = { expect_nothing_within: { ms: 100 } };
    for (const [terminal, ok] of [
      [end, true],
      [error, false],
    ] as const) {
      const outcome = await settledOutcome([credit, item(2), terminal, quiet]);
      expect(outcome?.ok).toBe(ok);
      if (ok) expect(outcome).toEqual({ ok, value: [uint(1n), uint(2n)], trailers: undefined });
      else expect((outcome as { error: StatusError }).error.code).toBe(StatusCode.INTERNAL);
    }
  });

  const endings: Record<string, { steps: Json[]; welcomed?: Json }> = {
    "a server CLOSE": {
      steps: [
        { expect: { stream: 0, type: 7, header: "{6: 7}", data: null } },
        { expect_close: { code: "GOING_AWAY", within_ms: 1000 } },
      ],
    },
    "a transport drop": { steps: [{ close_transport: {} }] },
    "the client's own close": {
      steps: [
        { expect: { stream: 2, type: 19, header: null, data: "1" } },
        { expect_close: { code: "PROTOCOL_ERROR", within_ms: 1000 } },
      ],
    },
    "the client's API close": {
      steps: [
        { send: { stream: 0, type: 7, header: '{6: 0, 7: "bye"}', data: null } },
        { expect_close: { code: "NORMAL", within_ms: 1000 } },
      ],
    },
    "the idle timeout": {
      steps: [{ expect_close: { code: "IDLE_TIMEOUT", within_ms: 400 } }],
      welcomed: welcome(60000, 300, ["calls", "streams"]),
    },
  };
  for (const [name, { steps, welcomed }] of Object.entries(endings)) {
    it(`settle a server stream waiting after an item when the session ends by ${name}`, async () => {
      const outcome = await settledOutcome(steps, welcomed);
      expect(outcome?.ok).toBe(false);
      expect((outcome as { error: StatusError }).error.code).toBe(StatusCode.UNAVAILABLE);
    });
  }
});

describe("client methods in client scripts", () => {
  async function handled(id: string) {
    const run = await runClientScript(byId(id));
    return run.handled.map(({ method, event }) => `${event} ${method}`);
  }

  it("fire the handler's signal on CANCEL before it settles", async () => {
    expect(await handled("client-server-call-cancel")).toEqual([
      "start chat/confirm",
      "abort chat/confirm",
      "settle chat/confirm",
    ]);
  });

  it("run a NOTIFY handler once, and log a NOTIFY without one", async () => {
    expect(await handled("client-notify-handled")).toEqual(["start chat/systemNotice", "settle chat/systemNotice"]);
    const run = await runClientScript(byId("client-notify-unhandled"));
    expect(run.warnings).toEqual(['pavia: NOTIFY to unknown method "chat/systemNotice"']);
  });

  it("start the second NOTIFY handler only after the first settled", async () => {
    const run = await runClientScript(byId("client-notify-in-order"));
    const [start1, settle1, start2] = run.handled;
    expect(run.handled.map(({ event }) => event)).toEqual(["start", "settle", "start", "settle"]);
    expect(settle1?.at).toBe((start1?.at ?? 0) + 100);
    expect(start2?.at).toBeGreaterThanOrEqual(settle1?.at ?? Infinity);
  });

  it("never start a handler for a CALL refused before dispatch", async () => {
    for (const id of ["client-server-call-notification-method", "client-server-call-wrong-count"]) {
      expect(await handled(id), id).toEqual([]);
    }
    expect(await handled("client-server-call-max-calls")).toEqual([
      "start chat/confirm",
      "abort chat/confirm",
      "settle chat/confirm",
    ]);
  });

  it("close at the NOTIFY queue bound with one handler started", async () => {
    const run = await runClientScript(byId("client-notify-queue-bound"));
    expect(run.handled.map(({ event }) => event)).toEqual(["start"]);
    expect(run.connection?.closedWith).toMatchObject({ code: CloseCode.LIMIT_EXCEEDED, by: "local" });
  });

  it("close at the NOTIFY byte bound with one handler started", async () => {
    const run = await runClientScript(byId("client-notify-queue-bytes"));
    expect(run.handled.map(({ event }) => event)).toEqual(["start"]);
    expect(run.connection?.closedWith).toMatchObject({ code: CloseCode.LIMIT_EXCEEDED, by: "local" });
  });
});

describe("the client runner", () => {
  it("reports one contractMismatch event and one warning for the mismatch script", async () => {
    let events = 0;
    const run = await runClientScript(byId("client-contract-mismatch-stays-open"), {
      onConnection: (connection) => connection.addEventListener("contractMismatch", () => events++),
    });
    expect([events, run.warnings.length]).toEqual([1, 1]);
    expect(run.connection?.closedWith).toBeUndefined();
  });

  it("configures the client from the first HELLO send", async () => {
    const json = { send: { stream: 0, type: 1, header: '{16: ["json"], ...}', data: null } };
    await runClientScript(script([json]));
    const window = { send: { stream: 0, type: 1, header: "{21: {40: 65536}, ...}", data: null } };
    await runClientScript(script([window]));
  });

  it("reports no mismatch when the fingerprints agree", async () => {
    const run = await runClientScript(byId("client-handshake-answers-ping"));
    expect([run.connection?.contractMismatch, run.warnings]).toEqual([undefined, []]);
  });

  it("names the step whose send does not match", async () => {
    const hello = { send: { stream: 0, type: 1, header: '{14: [1], 16: ["json"], ...}', data: null } };
    await expect(runClientScript(script([HELLO, hello]))).rejects.toThrow("step 2 (send): the client sent nothing");
    const version = { send: { stream: 0, type: 1, header: "{14: [2], ...}", data: null } };
    await expect(runClientScript(script([version]))).rejects.toThrow("step 1 (send): header does not match");
  });

  it("fails on a closed map with keys the client sends besides", async () => {
    const closed = { send: { stream: 0, type: 1, header: '{14: [1], 16: ["cbor"], 18: ["calls"]}', data: null } };
    await expect(runClientScript(script([closed]))).rejects.toThrow("step 1 (send): header does not match");
  });

  it("fails when connect() rejects and no step expects the close", async () => {
    for (const steps of [[HELLO, REFUSED], [HELLO, REFUSED, { wait: { ms: 100 } }]]) {
      await expect(runClientScript(script(steps))).rejects.toThrow("connect() failed and no step expects it");
    }
    const closes = { expect_close: { code: "PROTOCOL_ERROR", within_ms: 1000 } };
    expect((await runClientScript(script([HELLO, REFUSED, closes]))).connection).toBeUndefined();
    expect((await runClientScript(script([HELLO, { close_transport: {} }]))).connection).toBeUndefined();
  });

  it("fails a step that acts on a transport the client already closed", async () => {
    const ping = { expect: { stream: 0, type: 4, header: null, data: null } };
    const drop = { close_transport: {} };
    const cases: [Json[], string][] = [
      [[HELLO, REFUSED, drop], "step 3 (close_transport)"],
      [[HELLO, REFUSED, ping], "step 3 (expect)"],
      [[HELLO, drop, drop], "step 3 (close_transport)"],
      [[HELLO, welcome(), drop, ping], "step 4 (expect)"],
    ];
    for (const [steps, where] of cases) {
      await expect(runClientScript(script(steps))).rejects.toThrow(`${where}: the transport is already closed`);
    }
  });

  it("fails on another close code", async () => {
    const steps = [HELLO, welcome(), { expect_close: { code: "NORMAL", within_ms: 50 } }];
    await expect(runClientScript(script(steps))).rejects.toThrow("step 3 (expect_close): the client did not close");
    const late = [HELLO, welcome(60000, 300), { expect_close: { code: "NORMAL", within_ms: 1000 } }];
    await expect(runClientScript(script(late))).rejects.toThrow("closed with 4005, not 4000");
  });

  it("fails when the client sends during expect_nothing_within", async () => {
    const steps = [HELLO, welcome(), { send: { stream: 0, type: 7, header: "{6: 0}", data: null } }];
    await runClientScript(script(steps));
    const quiet = [HELLO, { expect_nothing_within: { ms: 11000 } }];
    await expect(runClientScript(script(quiet))).rejects.toThrow("step 2 (expect_nothing_within): the client sent 1");
  });

  it("fails expect_nothing_within on a frame sent before it and on a closed transport", async () => {
    const quiet = { expect_nothing_within: { ms: 100 } };
    const unread = "step 3 (expect_nothing_within): the client sent 1 frames";
    await expect(runClientScript(script([HELLO, REFUSED, quiet]))).rejects.toThrow(unread);
    const bye = { send: { stream: 0, type: 7, header: '{6: 0, 7: "bye"}', data: null } };
    const closes = [HELLO, welcome(), bye, { expect_nothing_within: { ms: 2000 } }];
    const closed = "step 4 (expect_nothing_within): the client closed its transport with 4000";
    await expect(runClientScript(script(closes))).rejects.toThrow(closed);
    const dropped = [HELLO, welcome(), { close_transport: {} }, quiet];
    const ended = "step 4 (expect_nothing_within): the transport is already closed";
    await expect(runClientScript(script(dropped))).rejects.toThrow(ended);
  });

  it("leaves the client's PONG out of expect_nothing_within", async () => {
    const ping = { expect: { stream: 0, type: 4, header: null, data: null, data_hex: "01 02" } };
    await runClientScript(script([HELLO, welcome(), ping, { expect_nothing_within: { ms: 100 } }]));
  });

  it("answers the client's PING on its own unless a step sends PING", async () => {
    const steps = [HELLO, welcome(100, 400), { wait: { ms: 1000 } }, { expect_nothing_within: { ms: 50 } }];
    const run = await runClientScript(script(steps));
    expect(run.connection?.closedWith).toBeUndefined();
  });

  it("refuses an expect with a pattern and a capture", async () => {
    const pattern = { expect: { stream: 0, type: 2, header: "{15: 1, ...}", data: null } };
    await expect(runClientScript(script([HELLO, pattern]))).rejects.toThrow("an expect is concrete");
    const capture = { expect: { ...(welcome().expect as Json), capture: { session: "header.19" } } };
    await expect(runClientScript(script([HELLO, capture]))).rejects.toThrow("captures nothing");
    const sent = { send: { ...(HELLO.send as Json), capture: { version: "header.14" } } };
    await expect(runClientScript(script([sent]))).rejects.toThrow("captures nothing");
  });

  describe("on a server stream", () => {
    const STREAMS = '{14: [1], 16: ["cbor"], 18: ["calls", "streams"], ...}';
    const hello = { send: { stream: 0, type: 1, header: STREAMS, data: null } };
    const call = { send: { stream: 2, type: 16, header: '{2: "peer/count", 5: 1}', data: "[3]" } };
    const item = (n: number) => ({ expect: { stream: 2, type: 17, header: null, data: String(n) } });
    const credit = { send: { stream: 2, type: 22, header: "{25: 1}", data: null } };
    const cancel = { send: { stream: 2, type: 21, header: null, data: null } };
    const cancelled = { expect: { stream: 2, type: 20, header: '{6: 1, 7: "cancelled"}', data: null } };
    const quiet = { expect_nothing_within: { ms: 100 } };
    const streams = welcome(15000, 45000, ["calls", "streams"]);

    it("takes one more item at each CREDIT send but the one for an item it already took", async () => {
      const steps = [hello, streams, call, item(1), credit, item(2), credit, cancel, cancelled, quiet];
      const [stream] = await Promise.all((await runClientScript(script(steps))).calls.values());
      const taken = [1n, 2n].map((value) => ({ kind: "uint", value }));
      expect(stream).toEqual({ ok: true, value: taken, trailers: undefined });
    });

    it("aborts the call at a CANCEL send while the loop waits for an item", async () => {
      const steps = [hello, streams, call, cancel, cancelled, quiet];
      const [stream] = await Promise.all((await runClientScript(script(steps))).calls.values());
      expect(stream?.ok).toBe(false);
      expect(((stream as { error: unknown }).error as StatusError).code).toBe(StatusCode.CANCELLED);
    });

    it("refuses a CREDIT send on a stream with no server or bidi stream CALL sent before it", async () => {
      const unary = { send: { ...call.send, header: '{2: "peer/count", 5: 0}' } };
      const refused = "step 4: a CREDIT send on stream 2 follows no server-stream or bidi CALL send";
      await expect(runClientScript(script([hello, welcome(), unary, credit]))).rejects.toThrow(refused);
    });

    it("refuses an ITEM or END send on a stream with no client-stream or bidi CALL sent before it", async () => {
      const item = { send: { stream: 2, type: 17, header: null, data: "1" } };
      const refused = "step 4: an ITEM send on stream 2 follows no client-stream or bidi CALL send";
      await expect(runClientScript(script([hello, welcome(), call, item]))).rejects.toThrow(refused);
    });

    it("refuses a repeated CALL, END or CANCEL, a send after END or CANCEL, a CALL off the next stream", async () => {
      const upload = { send: { ...call.send, header: '{2: "peer/count", 5: 2}' } };
      const end = { send: { stream: 2, type: 18, header: null, data: null } };
      const repeated = "is repeated: the client sends it once";
      const cases: [Json[], string][] = [
        [[{ send: { ...call.send, repeat: 2 } }], `step 3: a CALL send on stream 2 ${repeated}`],
        [[upload, { send: { ...end.send, repeat: 2 } }], `step 4: an END send on stream 2 ${repeated}`],
        [[call, { send: { ...cancel.send, repeat: 2 } }], `step 4: a CANCEL send on stream 2 ${repeated}`],
        [[upload, end, end], "step 5: an END send on stream 2 comes after an END send"],
        [[call, cancel, cancel], "step 5: a CANCEL send on stream 2 comes after a CANCEL send"],
        [[upload, cancel, end], "step 5: an END send on stream 2 comes after a CANCEL send"],
        [[call, call], "step 4: a CALL send opens stream 2, not the next client stream 4"],
      ];
      for (const [steps, refused] of cases) {
        await expect(runClientScript(script([hello, welcome(), ...steps]))).rejects.toThrow(refused);
      }
    });

    it("refuses a CANCEL or CREDIT send after the server ended the call", async () => {
      const unary = { send: { ...call.send, header: '{2: "peer/count", 5: 0}' } };
      const result = { expect: { stream: 2, type: 19, header: null, data: "1" } };
      const end = { expect: { stream: 2, type: 18, header: null, data: null } };
      const cases: [Json[], string][] = [
        [[unary, result, cancel], "step 5: a CANCEL send on stream 2 comes after the server's RESULT"],
        [[call, item(1), end, cancel], "step 6: a CANCEL send on stream 2 comes after the server's END"],
        [[call, item(1), end, credit], "step 6: a CREDIT send on stream 2 comes after the server's END"],
      ];
      for (const [steps, refused] of cases) {
        await expect(runClientScript(script([hello, streams, ...steps]))).rejects.toThrow(refused);
      }
    });

    it("refuses a CANCEL or CREDIT send once both ENDs of a bidi stream are in", async () => {
      const bidi = { send: { ...call.send, header: '{2: "peer/count", 5: 3}' } };
      const upload = { send: { stream: 2, type: 17, header: null, data: "1" } };
      const ends = { send: { stream: 2, type: 18, header: null, data: null } };
      const ended = { expect: { stream: 2, type: 18, header: null, data: null } };
      const cases: [Json[], string][] = [
        [[bidi, ends, ended, cancel], "step 6: a CANCEL send on stream 2 comes after the server's END"],
        [[bidi, upload, ended, ends, credit], "step 7: a CREDIT send on stream 2 comes after an END send"],
      ];
      for (const [steps, refused] of cases) {
        await expect(runClientScript(script([hello, streams, ...steps]))).rejects.toThrow(refused);
      }
    });

    it("refuses a CALL send of a shape it does not drive", async () => {
      const unknown = { send: { ...call.send, header: '{2: "peer/count", 5: 4}' } };
      await expect(runClientScript(script([hello, welcome(), unknown]))).rejects.toThrow("step 3 (send): shape 4");
    });
  });

  it("refuses a CALL send with a pattern in its header or data", async () => {
    for (const [header, data] of [
      ['{2: "m", 5: 0, ...}', "[]"],
      ['{2: "m", 5: 0}', "[*]"],
    ]) {
      const call = { send: { stream: 2, type: 16, header, data } };
      await expect(runClientScript(script([HELLO, welcome(), call]))).rejects.toThrow("a CALL send is concrete");
    }
  });

  it("refuses an ITEM send with a pattern in its data", async () => {
    const upload = { send: { stream: 2, type: 16, header: '{2: "m", 5: 2}', data: "[]" } };
    const item = { send: { stream: 2, type: 17, header: null, data: "*" } };
    const steps = [HELLO, welcome(), upload, item];
    await expect(runClientScript(script(steps))).rejects.toThrow("an ITEM send is concrete");
  });

  it("holds each stopped client-stream handler until the caller's END of its own call", async () => {
    const base = byId("client-server-client-stream-stops-reading");
    const [hello, welcomed] = base["steps"] as Json[];
    const opened = (stream: number) => ({
      expect: { stream, type: 16, header: '{2: "chat/upload", 5: 2}', data: "[]" },
    });
    const item = (stream: number) => ({ expect: { stream, type: 17, header: null, data: "1" } });
    const credit = (stream: number) => ({ send: { stream, type: 22, header: "{25: 1}", data: null } });
    const end = (stream: number) => ({ expect: { stream, type: 18, header: null, data: null } });
    const result = (stream: number) => ({ send: { stream, type: 19, header: null, data: "5" } });
    const quiet = { expect_nothing_within: { ms: 100 } };
    const steps = [hello, welcomed, opened(1), item(1), credit(1), opened(3), item(3), credit(3)];
    steps.push(end(3), result(3), quiet, end(1), result(1), quiet);
    const run = await runClientScript({ ...script(steps as Json[]), handlers: base["handlers"] });
    expect(run).toBeDefined();
  });

  it("yields an ITEM send's data once for each of its repeats", async () => {
    const hello = { send: { stream: 0, type: 1, header: '{18: ["calls", "streams"], ...}', data: null } };
    const upload = { send: { stream: 2, type: 16, header: '{2: "peer/upload", 5: 2}', data: "[]" } };
    const items = { send: { stream: 2, type: 17, header: null, data: "7", repeat: 2 } };
    const end = { send: { stream: 2, type: 18, header: null, data: null } };
    const result = { expect: { stream: 2, type: 19, header: null, data: "2" } };
    const steps = [hello, welcome(15000, 45000, ["calls", "streams"]), upload, items, end, result];
    const run = await runClientScript(script(steps));
    expect(await run.calls.get(2)).toEqual({ ok: true, value: { kind: "uint", value: 2n }, trailers: undefined });
  });

  it("sends and matches a json data section as its exact text", async () => {
    const data = '{"n":1}';
    const variants: [string, Json][] = [
      ["json", {}],
      ["cbor", { codec: "json" }],
      ["json", { data_hex: "01" }],
    ];
    for (const [codec, extra] of variants) {
      const ping = { stream: 0, type: 4, header: null, data, ...extra };
      const pong = { ...ping, type: 5 };
      await runClientScript({ ...script([HELLO, welcome(), { expect: ping }, { send: pong }]), codec });
      const other = { ...pong, data: '{"n":2}' };
      const steps = [HELLO, welcome(), { expect: ping }, { send: other }];
      await expect(runClientScript({ ...script(steps), codec })).rejects.toThrow("step 4 (send): data bytes differ");
    }
  });

  it("refuses a send on a server stream that answers no CALL expected before it", async () => {
    const call = { expect: { stream: 1, type: 16, header: '{2: "chat/confirm", 5: 0}', data: "[]" } };
    const result = { send: { stream: 1, type: 19, header: null, data: "true" } };
    const cases: [Json[], string][] = [
      [[HELLO, result], "step 2: a RESULT send on stream 1 follows no CALL expected on it"],
      [[HELLO, welcome(), call, { send: { ...result.send, type: 21 } }], "step 4: a client sends no frame type 21"],
      [[HELLO, welcome(), call, { send: { ...result.send, stream: 3 } }], "step 4: a RESULT send on stream 3"],
    ];
    for (const [steps, refused] of cases) {
      await expect(runClientScript(script(steps))).rejects.toThrow(refused);
    }
  });

  it("refuses a second answer, one on a used or lower server stream, and one of an earlier transport", async () => {
    const call = (stream: number) => ({
      expect: { stream, type: 16, header: '{2: "chat/confirm", 5: 0}', data: "[]" },
    });
    const answer = (stream: number) => ({ send: { stream, type: 19, header: null, data: "true" } });
    const cases: [Json[], string][] = [
      [[call(1), answer(1), answer(1)], "step 5: a RESULT send on stream 1 comes after a RESULT send"],
      [[call(3), answer(3), call(3), answer(3)], "step 6: a RESULT send on stream 3 comes after a RESULT send"],
      [[call(3), answer(3), call(1), answer(1)], "step 6: a RESULT send on stream 1 follows no CALL expected on it"],
      [
        [call(3), { close_transport: {} }, HELLO, welcome(), call(1), answer(1), answer(3)],
        "step 9: a RESULT send on stream 3 follows no CALL expected on it",
      ],
    ];
    for (const [steps, refusal] of cases) {
      await expect(runClientScript(script([HELLO, welcome(), ...steps]))).rejects.toThrow(refusal);
    }
  });

  it("refuses a handler whose returns has a pattern", async () => {
    const handlers = { "chat/confirm": { kind: "call", params: [], returns: "*" } };
    await expect(runClientScript({ ...script([HELLO]), handlers })).rejects.toThrow("chat/confirm returns is concrete");
  });

  it("refuses an unknown codec", async () => {
    await expect(runClientScript({ ...script([HELLO]), codec: "xml" })).rejects.toThrow("unknown codec xml");
  });

  it("refuses a script whose first step is not a send of HELLO", async () => {
    const ping = { send: { stream: 0, type: 4, header: null, data: null } };
    for (const steps of [[], [ping], [{ wait: { ms: 1 } }, HELLO], [welcome(), HELLO]]) {
      await expect(runClientScript(script(steps))).rejects.toThrow("the first step is not a send of HELLO");
    }
  });

  it("refuses a step that is not one verb, an unknown close code name and a $name in a send", async () => {
    for (const step of [{}, { wait: { ms: 1 }, expect_nothing_within: { ms: 1 } }]) {
      await expect(runClientScript(script([HELLO, step]))).rejects.toThrow("step 2: a step has exactly one verb");
    }
    const unknown = { expect_close: { code: "CLOSED", within_ms: 50 } };
    await expect(runClientScript(script([HELLO, unknown]))).rejects.toThrow("step 2: unknown close code CLOSED");
    const send = { send: { stream: 0, type: 1, header: "{14: $versions, ...}", data: null } };
    await expect(runClientScript(script([send]))).rejects.toThrow("step 1: a client script uses no $name");
  });
});
