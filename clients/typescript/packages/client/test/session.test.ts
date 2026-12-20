import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { CloseCode, type SessionOptions, type Welcome } from "../src/index.js";
import {
  CLIENT_INFO,
  ClientSession,
  closeReason,
  DEFAULT_HEADER_LIMITS,
  decodeFrame,
  decodeHeader,
  encodeHeader,
  encodeMessages,
  type Frame,
  MAX_FRAME_CEILING,
  MAX_WINDOW,
  type SessionOutput,
  type StreamKind,
  type StreamHandle,
  toRawFrame,
} from "../src/wire/index.js";
import { idSpaceLeft } from "../src/session.js";
import {
  concat,
  CONTRACT,
  encodeError,
  EVERY_FRAME,
  framesOnStreams,
  HB,
  IDLE,
  message,
  messageOf,
  welcome,
} from "./support.js";

function drain(session: ClientSession): SessionOutput[] {
  const out: SessionOutput[] = [];
  for (let o = session.pollOutput(); o !== undefined; o = session.pollOutput()) out.push(o);
  return out;
}

function sentOnStreams(outputs: readonly SessionOutput[]): { stream: number; frame: Frame }[] {
  return outputs.flatMap((o) => (o.kind === "transmit" ? framesOnStreams(o.data) : []));
}

function sent(outputs: readonly SessionOutput[]): Frame[] {
  return sentOnStreams(outputs).map(({ frame }) => frame);
}

function typesOnStreams(outputs: readonly SessionOutput[]): [number, Frame["type"]][] {
  return sentOnStreams(outputs).map(({ stream, frame }) => [stream, frame.type]);
}

function kinds(outputs: readonly SessionOutput[]): string[] {
  return outputs.map((o) => (o.kind === "transmit" ? `transmit ${sent([o]).map((f) => f.type).join(",")}` : o.kind));
}

function established(options: SessionOptions = {}, fields: Partial<Welcome> = {}): ClientSession {
  const session = new ClientSession(options, 0);
  session.handleInput({ kind: "open" }, 0);
  drain(session);
  session.handleInput({ kind: "message", data: message(welcome(fields)) }, 10);
  drain(session);
  return session;
}

const CALL = { type: "CALL", method: "chat/send", shape: 0n, data: new Uint8Array(0) } as Frame;
const NOTIFY: Frame = { type: "NOTIFY", method: "chat/typing", data: new Uint8Array(0) };
const RESULT: Frame = { type: "RESULT", data: new Uint8Array(0) };
const ERROR: Frame = { type: "ERROR", code: 13n, msg: "no", data: new Uint8Array(0) };
const CANCEL: Frame = { type: "CANCEL" };
const LANE_OPEN: Frame = { type: "LANE_OPEN", lane: 1n };
const ITEM: Frame = { type: "ITEM", data: new Uint8Array(0) };
const BIDI = { ...CALL, shape: 3n } as Frame;

/** A client stream of `session` whose opening frame, a unary CALL unless given, has left. */
function opened(session: ClientSession, opening: Frame = CALL): StreamHandle {
  const stream = session.open(opening, 10);
  drain(session);
  return stream;
}

/** A session with `server-calls` granted and a unary server call open on each of `streams`, its CALL received. */
function servingCalls(...streams: number[]): ClientSession {
  const caps = ["server-calls"];
  const session = established({ caps }, grant(caps));
  session.handleInput({ kind: "message", data: concat(streams.map((stream) => message(CALL, stream))) }, 10);
  drain(session);
  return session;
}

/** `session` with client stream 2 opened: its CALL has left. */
function withStream(session: ClientSession): ClientSession {
  opened(session);
  return session;
}

const RESUME_FIELDS = { token: new Uint8Array(16).fill(1), resumeWindow: 30_000n };

/** WELCOME fields granting `caps`, with the fields spec 7.2 asks for when `resume` is among them. */
function grant(caps: readonly string[]): Partial<Welcome> {
  return { caps: [...caps], ...(caps.includes("resume") ? RESUME_FIELDS : {}) };
}

const NOTHING = new Uint8Array(0);

function closeOf(outputs: readonly SessionOutput[]): { code: number; reason: string } | undefined {
  const close = outputs.find((o) => o.kind === "close_transport");
  return close?.kind === "close_transport" ? { code: close.code, reason: close.reason } : undefined;
}

describe("client session", () => {
  it("sends HELLO when the transport opens and is established by WELCOME", () => {
    const session = new ClientSession({ codecs: ["cbor", "json"], contract: CONTRACT }, 0);
    expect(drain(session)).toEqual([]);
    session.handleInput({ kind: "open" }, 1);
    const [hello] = sent(drain(session));
    expect(hello).toMatchObject({
      type: "HELLO",
      versions: [1n],
      codecs: ["cbor", "json"],
      client: CLIENT_INFO,
    });
    session.handleInput({ kind: "message", data: message(welcome()) }, 5);
    expect(kinds(drain(session))).toEqual(["established"]);
    expect(session.welcome?.session).toBe("s1");
    expect(session.pollTimeout()).toBe(5 + HB);
  });

  it("names this package and its version in HELLO", () => {
    const text = readFileSync(new URL("../package.json", import.meta.url), "utf8");
    const manifest = JSON.parse(text) as { version: string };
    expect(CLIENT_INFO).toEqual({ name: "pavia-ts", version: manifest.version });
  });

  it("refuses a message that arrives before the transport is open", () => {
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "message", data: message(welcome()) }, 1);
    const out = drain(session);
    expect(sent(out)).toEqual([]);
    expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    expect(session.welcome).toBeUndefined();
    session.handleInput({ kind: "open" }, 2);
    expect(drain(session)).toEqual([]);
  });

  it("refuses options no server accepts before anything is sent", () => {
    expect(encodeError(() => new ClientSession({ limits: { maxFrame: 32_768n } }, 0)).kind).toBe("limits_below_floor");
    expect(encodeError(() => new ClientSession({ limits: { window: 1n } }, 0)).kind).toBe("limits_below_floor");
    expect(encodeError(() => new ClientSession({ contract: new Uint8Array(31) }, 0)).kind).toBe("invalid_field");
  });

  it("answers PING with PONG carrying the same bytes", () => {
    const session = established();
    session.handleInput({ kind: "message", data: message({ type: "PING", data: Uint8Array.of(1, 2, 3) }) }, 20);
    expect(sent(drain(session))).toEqual([{ type: "PONG", data: Uint8Array.of(1, 2, 3) }]);
  });

  it("sends PING after hb with nothing sent, and sending or opening a stream moves the next one", () => {
    const session = established();
    session.handleInput({ kind: "timeout" }, 10 + HB - 1);
    expect(drain(session)).toEqual([]);
    session.handleInput({ kind: "timeout" }, 10 + HB);
    expect(sent(drain(session))).toEqual([{ type: "PING", data: new Uint8Array(0) }]);
    expect(session.pollTimeout()).toBe(10 + 2 * HB);
    session.send(0, NOTIFY, 10 + HB + 30);
    drain(session);
    expect(session.pollTimeout()).toBe(10 + HB + 30 + HB);
    session.open(CALL, 10 + HB + 50);
    drain(session);
    expect(session.pollTimeout()).toBe(10 + HB + 50 + HB);
  });

  it("closes with IDLE_TIMEOUT when nothing arrives for idle, and a late message still counts", () => {
    const session = established({}, { hb: 10_000n });
    session.handleInput({ kind: "message", data: message({ type: "PONG", data: new Uint8Array(0) }) }, 10 + IDLE);
    expect(drain(session)).toEqual([]);
    session.handleInput({ kind: "timeout" }, 10 + IDLE);
    expect(drain(session)).toEqual([]);
    session.handleInput({ kind: "timeout" }, 10 + 2 * IDLE);
    const out = drain(session);
    expect(sent(out)).toEqual([{ type: "CLOSE", code: BigInt(CloseCode.IDLE_TIMEOUT) }]);
    expect(closeOf(out)).toEqual({ code: 4000 + CloseCode.IDLE_TIMEOUT, reason: "" });
    expect(out.at(-1)).toEqual({
      kind: "ended",
      ending: { kind: "closed", code: CloseCode.IDLE_TIMEOUT, by: "local" },
    });
    expect(session.pollTimeout()).toBeUndefined();
  });

  it("closes with HANDSHAKE_TIMEOUT when WELCOME does not come in time", () => {
    const opened = new ClientSession({ handshakeTimeout: 100 }, 0);
    opened.handleInput({ kind: "open" }, 0);
    drain(opened);
    expect(opened.pollTimeout()).toBe(100);
    opened.handleInput({ kind: "message", data: message(welcome()) }, 100);
    const out = drain(opened);
    expect(sent(out).map((f) => f.type)).toEqual(["CLOSE"]);
    expect(closeOf(out)?.code).toBe(4000 + CloseCode.HANDSHAKE_TIMEOUT);
    const connecting = new ClientSession({ handshakeTimeout: 100 }, 0);
    connecting.handleInput({ kind: "timeout" }, 100);
    expect(kinds(drain(connecting))).toEqual(["close_transport", "ended"]);
  });

  it("ends on REJECT with its code, message and retry", () => {
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "open" }, 0);
    drain(session);
    const reject: Frame = { type: "REJECT", code: BigInt(CloseCode.UNAUTHENTICATED), msg: "no", retry: 500n };
    session.handleInput({ kind: "message", data: message(reject) }, 1);
    const out = drain(session);
    expect(closeOf(out)).toEqual({ code: 4000 + CloseCode.UNAUTHENTICATED, reason: "no" });
    expect(out.at(-1)).toEqual({
      kind: "ended",
      ending: { kind: "rejected", code: CloseCode.UNAUTHENTICATED, msg: "no", retry: 500n },
    });
  });

  it("closes with PROTOCOL_ERROR on a text message, a truncated WsFrame or an oversized message", () => {
    const truncated = message({ type: "PING", data: Uint8Array.of(1) }).subarray(0, 4);
    for (const data of ["hello", truncated, new Uint8Array(2 * 1_048_576 + 1)]) {
      const session = established();
      session.handleInput({ kind: "message", data }, 20);
      const out = drain(session);
      const label = typeof data === "string" ? data : String(data.length);
      expect(closeOf(out)?.code, label).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("closes with FRAME_TOO_LARGE for a frame above this side's max_frame", () => {
    const session = established({ limits: { maxFrame: 65_536n } });
    const big = message({ type: "ITEM", data: new Uint8Array(70_000) } as Frame, 2);
    session.handleInput({ kind: "message", data: big }, 20);
    expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.FRAME_TOO_LARGE);
  });

  it("ends on the peer's CLOSE, an unknown code read as INTERNAL", () => {
    const session = established();
    session.handleInput({ kind: "message", data: message({ type: "CLOSE", code: 99n, msg: "bye" }) }, 20);
    const out = drain(session);
    expect(closeOf(out)).toEqual({ code: 4000 + CloseCode.INTERNAL, reason: "bye" });
    expect(out.at(-1)).toEqual({
      kind: "ended",
      ending: { kind: "closed", code: CloseCode.INTERNAL, msg: "bye", by: "peer" },
    });
    session.handleInput({ kind: "message", data: message({ type: "PING", data: new Uint8Array(0) }) }, 30);
    expect(drain(session)).toEqual([]);
  });

  it("reads a transport that closes without CLOSE as lost, with its close code (spec 7.7)", () => {
    for (const code of [4000 + CloseCode.GOING_AWAY, 1006, undefined]) {
      const session = established();
      session.handleInput({ kind: "transport_closed", code }, 20);
      expect(drain(session)).toEqual([{ kind: "ended", ending: { kind: "transport_lost", code } }]);
    }
  });

  it("closes with CLOSE and 4000 + code, the reason cut to 123 bytes on a character boundary", () => {
    const session = established();
    const msg = `${"a".repeat(121)}é€`;
    session.close(CloseCode.GOING_AWAY, msg, 20);
    const out = drain(session);
    const cut = `${"a".repeat(121)}é`;
    expect(sent(out)).toEqual([{ type: "CLOSE", code: BigInt(CloseCode.GOING_AWAY), msg: cut }]);
    expect(closeOf(out)).toEqual({ code: 4000 + CloseCode.GOING_AWAY, reason: cut });
    const ending = { kind: "closed", code: CloseCode.GOING_AWAY, msg: cut, by: "local" };
    expect(out.at(-1)).toEqual({ kind: "ended", ending });
    expect(new TextEncoder().encode(closeReason("€".repeat(50))).length).toBe(123);
    expect(closeReason("\ud800")).toBe("");
    expect(closeReason(`\ufeff${"a".repeat(200)}`)).toBe(`\ufeff${"a".repeat(120)}`);
  });

  it("sends a close code that is not a CloseCode as INTERNAL", () => {
    const session = established();
    session.close(1.5 as CloseCode, undefined, 20);
    const out = drain(session);
    expect(session.ended).toBe(true);
    expect(closeOf(out)?.code).toBe(4000 + CloseCode.INTERNAL);
  });

  it("ends even with a close message that cannot be sent as it is", () => {
    for (const [msg, opened] of [["\ud800", true], ["x".repeat(20_000), true], ["y".repeat(70_000), false]] as const) {
      const session = opened ? established() : new ClientSession({}, 0);
      if (!opened) {
        session.handleInput({ kind: "open" }, 0);
        drain(session);
      }
      session.close(CloseCode.NORMAL, msg, 20);
      const out = drain(session);
      expect(session.ended).toBe(true);
      const close = sent(out).find((frame) => frame.type === "CLOSE") as { msg?: string } | undefined;
      expect(new TextEncoder().encode(close?.msg ?? "").length).toBeLessThanOrEqual(123);
    }
  });

  it("refuses a HELLO a server cannot read before WELCOME and a handshake timeout that is no number", () => {
    const token = (length: number) => ({ scheme: "bearer", token: "t".repeat(length) });
    for (const length of [20_000, 70_000]) {
      const refused = encodeError(() => new ClientSession({ auth: token(length) } as SessionOptions, 0));
      expect(refused.kind).toBe("frame_too_large");
    }
    expect(() => new ClientSession({ auth: token(10_000) } as SessionOptions, 0)).not.toThrow();
    for (const handshakeTimeout of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(() => new ClientSession({ handshakeTimeout }, 0)).toThrow(RangeError);
    }
  });

  it("closes with PROTOCOL_ERROR on a frame on the wrong kind of stream or in the wrong direction", () => {
    const cases: [Frame, number][] = [
      [{ type: "CLOSE", code: 0n }, 2],
      [{ type: "PING", data: new Uint8Array(0) }, 4],
      [welcome(), 2],
      [CANCEL, 0],
      [{ type: "END" }, 0],
      [{ type: "SUBSCRIBE", rid: 1n, channel: "c" } as Frame, 0],
      [{ type: "UNSUBSCRIBE", rid: 1n, channel: "c" } as Frame, 0],
    ];
    for (const [frame, stream] of cases) {
      const session = established();
      session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
      expect(closeOf(drain(session))?.code, `${frame.type} on ${stream}`).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("closes with PROTOCOL_ERROR on a WELCOME granting a capability HELLO did not request (spec 7.10)", () => {
    for (const [requested, granted, ok] of [
      [undefined, ["server-calls"], false],
      [["channels"], ["channels", "resume"], false],
      [["channels", "resume"], ["resume"], true],
      [undefined, ["calls"], true],
    ] as const) {
      const session = new ClientSession(requested === undefined ? {} : { caps: requested }, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(welcome(grant(granted))) }, 1);
      const expected = ok ? ["established"] : ["transmit CLOSE", "close_transport", "ended"];
      expect(kinds(drain(session)), granted.join(",")).toEqual(expected);
    }
  });

  it("closes with PROTOCOL_ERROR on a frame that needs a capability WELCOME did not grant", () => {
    const publication: Frame = { type: "PUBLICATION", channel: "c", offset: 1n, data: new Uint8Array(0) };
    const call: Frame = { type: "CALL", method: "m", shape: 0n, data: new Uint8Array(0) };
    const sequenced: Frame = { type: "NOTIFY", method: "m", seq: 1n, data: new Uint8Array(0) };
    const refused: [Frame, number, string[]][] = [
      [publication, 0, []],
      [{ type: "DATAGRAM", key: 1n, seq: 1n, data: new Uint8Array(0) }, 0, ["channels"]],
      [call, 3, []],
      [{ ...call, shape: 1n }, 3, ["server-calls"]],
      [sequenced, 0, ["channels"]],
    ];
    for (const [frame, stream, caps] of refused) {
      const session = established({ caps }, grant(caps));
      session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
      const what = `${frame.type} with ${caps.join(",")}`;
      expect(closeOf(drain(session))?.code, what).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
    const allowed: [Frame, number, string[]][] = [
      [publication, 0, ["channels"]],
      [call, 3, ["server-calls"]],
      [{ type: "NOTIFY", method: "m", data: new Uint8Array(0) }, 0, []],
      [sequenced, 0, ["resume"]],
    ];
    for (const [frame, stream, caps] of allowed) {
      const session = established({ caps }, grant(caps));
      session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
      expect(kinds(drain(session)), `${frame.type} with ${caps.join(",")}`).toEqual(["frame"]);
    }
  });

  it("closes with PROTOCOL_ERROR on a WELCOME whose limits leave out window (spec 7.2, WebSocket)", () => {
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "open" }, 0);
    drain(session);
    const limits = { maxCalls: 1n, maxFrame: 65_536n, maxSubs: 1n, maxDgram: 1n };
    session.handleInput({ kind: "message", data: message(welcome({ limits })) }, 1);
    expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("closes with PROTOCOL_ERROR on a session ID outside spec 7.2's form", () => {
    const ids: [string, boolean][] = [
      ["", false],
      ["a b", false],
      ["a/b", false],
      ["x".repeat(65), false],
      ["x".repeat(64), true],
      ["A-z_9", true],
    ];
    for (const [id, ok] of ids) {
      const session = new ClientSession({}, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(welcome({ session: id })) }, 1);
      expect(kinds(drain(session))[0], JSON.stringify(id)).toBe(ok ? "established" : "transmit CLOSE");
    }
  });

  it("closes with PROTOCOL_ERROR on a WELCOME user outside spec 7.2's bounds", () => {
    const users: [string | undefined, boolean][] = [
      ["", false],
      ["x".repeat(256), false],
      ["é".repeat(128), false],
      ["x".repeat(255), true],
      ["é".repeat(127) + "a", true],
      ["ana", true],
      [undefined, true],
    ];
    for (const [user, ok] of users) {
      const session = new ClientSession({}, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(user === undefined ? welcome() : welcome({ user })) }, 1);
      const outputs = drain(session);
      expect.soft(kinds(outputs)[0], JSON.stringify(user)).toBe(ok ? "established" : "transmit CLOSE");
      expect.soft(closeOf(outputs)?.code, JSON.stringify(user)).toBe(ok ? undefined : 4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("closes with PROTOCOL_ERROR on resume granted without token and resume_window", () => {
    const token = Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
    const cases: [Partial<Welcome>, boolean][] = [
      [{ caps: ["resume"] }, false],
      [{ caps: ["resume"], token }, false],
      [{ caps: ["resume"], resumeWindow: 30_000n }, false],
      [{ caps: ["resume"], token, resumeWindow: 30_000n }, true],
    ];
    for (const [fields, ok] of cases) {
      const session = new ClientSession({ caps: ["resume"] }, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(welcome(fields)) }, 1);
      expect(kinds(drain(session))[0], JSON.stringify(Object.keys(fields))).toBe(ok ? "established" : "transmit CLOSE");
    }
  });

  it("closes with PROTOCOL_ERROR on a WELCOME with hb or idle 0", () => {
    for (const fields of [{ hb: 0n }, { idle: 0n }]) {
      const session = new ClientSession({}, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(welcome(fields)) }, 1);
      expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("cuts a close reason to the longest valid prefix when the limit falls inside a character", () => {
    for (const char of ["\u00e9", "\u20ac", "\u{1F600}"]) {
      for (const ascii of [119, 120, 121, 122]) {
        const msg = `${"a".repeat(ascii)}${char}b`;
        const reason = closeReason(msg);
        const bytes = new TextEncoder().encode(reason).length;
        const fits = ascii + new TextEncoder().encode(char).length <= 123;
        expect([bytes, msg.startsWith(reason)], `${ascii} + ${char}`).toEqual([fits ? bytes : ascii, true]);
        expect(reason.length).toBeGreaterThan(0);
        if (!fits) expect(reason).toBe("a".repeat(ascii));
      }
    }
  });

  it("reports a WELCOME read in the message whose next frame closes the session", () => {
    const session = new ClientSession({ contract: CONTRACT }, 0);
    session.handleInput({ kind: "open" }, 0);
    drain(session);
    const data = concat([message(welcome({ contract: new Uint8Array(32).fill(9) })), message({ type: "END" }, 0)]);
    session.handleInput({ kind: "message", data }, 1);
    const out = drain(session);
    expect(kinds(out)).toEqual(["contract_mismatch", "established", "transmit CLOSE", "close_transport", "ended"]);
  });

  it("drops the frames still queued when it closes, and sends CLOSE first", () => {
    const session = established();
    session.send(opened(session), CANCEL, 20);
    session.close(CloseCode.NORMAL, undefined, 20);
    const out = drain(session);
    expect(sent(out).map((f) => f.type)).toEqual(["CLOSE"]);
    expect(out.at(-1)).toEqual({ kind: "ended", ending: { kind: "closed", code: CloseCode.NORMAL, by: "local" } });
  });

  it("sends nothing after CLOSE on every ending, and leaves each dropped opening frame without an ID", () => {
    const peerClose = message({ type: "CLOSE", code: 0n });
    const endings: [string, (session: ClientSession) => void, string[]][] = [
      ["local", (s) => s.close(CloseCode.NORMAL, undefined, 22), ["transmit CLOSE", "close_transport", "ended"]],
      ["peer", (s) => s.handleInput({ kind: "message", data: peerClose }, 22), ["close_transport", "ended"]],
      ["lost", (s) => s.handleInput({ kind: "transport_closed", code: 1006 }, 22), ["ended"]],
    ];
    for (const [name, end, expected] of endings) {
      const session = established();
      const left = opened(session, BIDI);
      const call = session.open(BIDI, 21);
      const lane = session.open(LANE_OPEN, 21);
      session.send(left, ITEM, 21);
      session.send(left, CANCEL, 21);
      session.send(0, NOTIFY, 21);
      session.send(call, ITEM, 21);
      session.send(0, { type: "DATAGRAM", key: 1n, seq: 1n, data: new Uint8Array(0) }, 21);
      end(session);
      const out = drain(session);
      expect(kinds(out), name).toEqual(expected);
      expect([left.id, call.id, lane.id], name).toEqual([2, undefined, undefined]);
      expect(out.at(-1), name).not.toHaveProperty("unsent");
      expect(session.lastStream, name).toBe(2);
    }
  });

  it("keeps the frames received and not yet handed on when the transport closes", () => {
    const session = withStream(established());
    session.handleInput({ kind: "message", data: message(RESULT, 2) }, 20);
    session.handleInput({ kind: "transport_closed", code: 1006 }, 21);
    expect(kinds(drain(session))).toEqual(["frame", "ended"]);
  });

  it("drops a HELLO still queued when REJECT ends the session", () => {
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "open" }, 0);
    session.handleInput({ kind: "message", data: message({ type: "REJECT", code: 1n, msg: "no" } as Frame) }, 1);
    const out = drain(session);
    expect(kinds(out)).toEqual(["close_transport", "ended"]);
    expect(out.at(-1)).not.toHaveProperty("unsent");
  });

  it("takes back a queued opening frame once, and nothing that has left, another session's or after the end", () => {
    const session = established();
    const left = opened(session);
    expect(session.withdraw(left)).toBe(false);
    const taken = session.open(CALL, 21);
    session.send(taken, CANCEL, 21);
    const kept = session.open(CALL, 21);
    const other = established().open(CALL, 21);
    expect([session.withdraw(taken), session.withdraw(taken)]).toEqual([true, false]);
    expect([session.withdraw(other), session.withdraw({ id: undefined })]).toEqual([false, false]);
    session.close(CloseCode.NORMAL, undefined, 22);
    const out = drain(session);
    expect(kinds(out)).toEqual(["transmit CLOSE", "close_transport", "ended"]);
    expect([taken.id, kept.id]).toEqual([undefined, undefined]);
    expect(session.withdraw(kept)).toBe(false);
  });

  it("counts a stream opened only once its opening frame leaves, so a withdrawn one never opens (6.1)", () => {
    const session = established();
    const taken = session.open(CALL, 20);
    session.withdraw(taken);
    drain(session);
    expect([session.lastStream, taken.id]).toEqual([0, undefined]);
  });

  it("gives the stream IDs to the opening frames that leave, so withdrawing the first of three leaves 2 and 4", () => {
    const session = established();
    const first = session.open(CALL, 20);
    const second = session.open(CALL, 20);
    const third = session.open(CALL, 20);
    expect(session.withdraw(first)).toBe(true);
    expect(typesOnStreams(drain(session))).toEqual([
      [2, "CALL"],
      [4, "CALL"],
    ]);
    expect([first.id, second.id, third.id, session.lastStream]).toEqual([undefined, 2, 4, 4]);
  });

  it("sends nothing on a withdrawn stream but the NOTIFY sent meanwhile, and gives the next call the next ID", () => {
    const session = established();
    const call = session.open(CALL, 20);
    session.send(0, NOTIFY, 20);
    session.send(call, CANCEL, 20);
    expect(session.withdraw(call)).toBe(true);
    expect(typesOnStreams(drain(session))).toEqual([[0, "NOTIFY"]]);
    const next = session.open(CALL, 21);
    expect(typesOnStreams(drain(session))).toEqual([[2, "CALL"]]);
    expect([call.id, next.id]).toEqual([undefined, 2]);
  });

  it("drops the frames held on an opening frame withdrawn after them, never sending them (spec 6.1)", () => {
    const session = established();
    const taken = session.open(CALL, 20);
    session.send(taken, CANCEL, 20);
    const kept = session.open(CALL, 20);
    session.send(kept, CANCEL, 20);
    expect(session.withdraw(taken)).toBe(true);
    expect(typesOnStreams(drain(session))).toEqual([
      [2, "CALL"],
      [2, "CANCEL"],
    ]);
    expect(kept.id).toBe(2);
  });

  it("drops an ITEM held on a withdrawn opening frame even when a later stream opens before it", () => {
    const session = established();
    const taken = session.open(BIDI, 20);
    const later = session.open(CALL, 20);
    session.send(taken, ITEM, 20);
    expect(session.withdraw(taken)).toBe(true);
    expect(typesOnStreams(drain(session))).toEqual([[2, "CALL"]]);
    expect(later.id).toBe(2);
  });

  it("sends the frames held on a queued opening frame after it, each in its own class", () => {
    const session = established();
    const cancelled = session.open(CALL, 20);
    session.send(cancelled, CANCEL, 20);
    const fed = session.open(BIDI, 20);
    session.send(fed, ITEM, 20);
    session.send(0, NOTIFY, 20);
    const out = typesOnStreams(drain(session));
    expect([...out].sort()).toEqual(
      [
        [0, "NOTIFY"],
        [2, "CALL"],
        [2, "CANCEL"],
        [4, "CALL"],
        [4, "ITEM"],
      ].sort(),
    );
    const at = (stream: number, type: Frame["type"]) => out.findIndex(([s, t]) => s === stream && t === type);
    expect(at(2, "CANCEL")).toBeGreaterThan(at(2, "CALL"));
    expect(at(2, "CANCEL")).toBeLessThan(at(4, "CALL"));
    expect(at(4, "ITEM")).toBeGreaterThan(at(4, "CALL"));
    expect([cancelled.id, fed.id]).toEqual([2, 4]);
  });

  it("refuses a withdrawn stream, always, and sends nothing (spec 6.1)", () => {
    const session = established();
    const taken = session.open(CALL, 20);
    const later = session.open(CALL, 20);
    expect(session.withdraw(taken)).toBe(true);
    expect(encodeError(() => session.send(taken, CANCEL, 21)).kind).toBe("invalid_value");
    expect(typesOnStreams(drain(session))).toEqual([[2, "CALL"]]);
    expect(encodeError(() => session.send(taken, CANCEL, 22)).kind).toBe("invalid_value");
    session.send(later, CANCEL, 22);
    expect(typesOnStreams(drain(session))).toEqual([[2, "CANCEL"]]);
  });

  it("refuses an even stream number, another session's stream and an object it did not hand out", () => {
    const session = established();
    const own = opened(session);
    const foreign = opened(established());
    const targets: [string, number | StreamHandle][] = [
      ["2", 2],
      ["4", 4],
      ["foreign", foreign],
      ["{ id: 2 }", { id: 2 }],
      ["{ id: undefined }", { id: undefined }],
    ];
    for (const [name, target] of targets) {
      expect(encodeError(() => session.send(target, CANCEL, 21)).kind, name).toBe("invalid_value");
    }
    session.send(own, CANCEL, 21);
    expect(typesOnStreams(drain(session))).toEqual([[2, "CANCEL"]]);
  });

  it("sends on 0, -0 and odd stream numbers and refuses what is not a non-negative safe integer when queued", () => {
    const session = servingCalls(3);
    session.send(0, NOTIFY, 20);
    session.send(-0, NOTIFY, 20);
    session.send(3, RESULT, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [3, "RESULT"],
      [0, "NOTIFY"],
      [0, "NOTIFY"],
    ]);
    for (const stream of [Number.NaN, 2.5, -2, -1, 2 ** 53, Number.POSITIVE_INFINITY]) {
      expect(encodeError(() => session.send(stream, RESULT, 21)).kind, String(stream)).toBe("stream_id_out_of_range");
    }
    expect(drain(session)).toEqual([]);
  });

  it("sends on each stream only the frames the client may send there now (spec 5.6, 6.2, 6.3)", () => {
    const caps = ["server-calls", "streams"];
    const control = "PING AUTH_REFRESH ACK NOTIFY SUBSCRIBE UNSUBSCRIBE DATAGRAM DGRAM_BIND EXTENSION";
    const END: Frame = { type: "END" };
    const serving = (opening: Frame, ...sent: Frame[]) => (session: ClientSession) => {
      session.handleInput({ kind: "message", data: message(opening, 3) }, 20);
      for (const frame of sent) session.send(3, frame, 20);
      return 3;
    };
    const shaped = (shape: bigint) => ({ ...CALL, shape }) as Frame;
    const cancelledByServer = (opening: Frame) => (session: ClientSession) => {
      session.handleInput({ kind: "message", data: concat([message(opening, 3), message(CANCEL, 3)]) }, 20);
      return 3;
    };
    const servers: [string, (session: ClientSession) => number, string, string?][] = [
      ["stream 0", () => 0, control],
      ["server unary call 3", serving(CALL), "RESULT ERROR EXTENSION"],
      ["server server-stream call 3", serving(shaped(1n)), "ITEM END ERROR EXTENSION"],
      ["server client-stream call 3", serving(shaped(2n)), "RESULT ERROR CREDIT EXTENSION"],
      ["server bidirectional call 3", serving(BIDI), "ITEM END ERROR CREDIT EXTENSION"],
      ["server server-stream call 3 after its END", serving(shaped(1n), END), ""],
      ["server bidirectional call 3 after its END", serving(BIDI, END), "CREDIT EXTENSION"],
      ["finished server call 3", serving(CALL, RESULT), ""],
      ["server server-stream call 3 after its CANCEL", cancelledByServer(shaped(1n)), "END ERROR EXTENSION", "ITEM"],
      ["server bidirectional call 3 after its CANCEL", cancelledByServer(BIDI), "END ERROR CREDIT EXTENSION", "ITEM"],
      ["server stream 3 never opened", () => 3, ""],
    ];
    const own: [string, Frame, Frame[], string, string?][] = [
      ["unary call", CALL, [], "CANCEL EXTENSION"],
      ["server-stream call", shaped(1n), [], "CANCEL CREDIT EXTENSION"],
      ["client-stream call", shaped(2n), [], "CANCEL ITEM END EXTENSION"],
      ["bidirectional call", BIDI, [], "CANCEL ITEM END CREDIT EXTENSION"],
      ["call of a shape spec 8.1 does not define", shaped(4n), [], "CANCEL EXTENSION"],
      ["lane", LANE_OPEN, [], "NOTIFY EXTENSION"],
      ["client-stream call after its END", shaped(2n), [END], "CANCEL EXTENSION"],
      ["bidirectional call after its END", BIDI, [END], "CANCEL CREDIT EXTENSION"],
      ["bidirectional call after its CANCEL", BIDI, [CANCEL], "CREDIT EXTENSION", "CANCEL"],
    ];
    const finishedOwn = (opening: Frame, last: Frame) => (session: ClientSession) => {
      const call = opened(session, opening);
      session.handleInput({ kind: "message", data: message(last, 2) }, 20);
      return call;
    };
    const rows: [string, (session: ClientSession) => number | StreamHandle, string, string?][] = [
      ...servers,
      ...own.flatMap(([kind, opening, sent, allowed, ignored]) => {
        const after = (call: StreamHandle, session: ClientSession) => {
          for (const frame of sent) session.send(call, frame, 20);
          return call;
        };
        return [
          [`${kind} (left)`, (session: ClientSession) => after(opened(session, opening), session), allowed, ignored],
          [`${kind} (queued)`, (session: ClientSession) => after(session.open(opening, 20), session), allowed, ignored],
        ] as [string, (session: ClientSession) => StreamHandle, string, string?][];
      }),
      ["finished unary call (left)", finishedOwn(CALL, RESULT), "EXTENSION", "CANCEL"],
      ["finished server-stream call (left)", finishedOwn(shaped(1n), END), "EXTENSION", "CANCEL CREDIT"],
    ];
    const count = (session: ClientSession, type: Frame["type"]) =>
      typesOnStreams(drain(session)).filter(([, sentType]) => sentType === type).length;
    for (const [kind, prepare, allowed, ignored = ""] of rows) {
      const verdicts = EVERY_FRAME.map((frame) => {
        const twin = established({ caps }, grant(caps));
        prepare(twin);
        const before = count(twin, frame.type);
        const session = established({ caps }, grant(caps));
        const stream = prepare(session);
        try {
          session.send(stream, frame, 20);
        } catch (error) {
          return `${frame.type} ${(error as { kind?: string }).kind ?? String(error)}`;
        }
        return `${frame.type} ${count(session, frame.type) > before ? "sent" : "ignored"}`;
      });
      const verdict = (type: Frame["type"]) =>
        allowed.split(" ").includes(type) ? "sent" : ignored.split(" ").includes(type) ? "ignored" : "invalid_value";
      expect(verdicts, kind).toEqual(EVERY_FRAME.map(({ type }) => `${type} ${verdict(type)}`));
    }
  });

  it("ignores a frame after the client's RESULT left on a server call (spec 6.1)", () => {
    const caps = ["server-calls"];
    const session = established({ caps }, grant(caps));
    session.handleInput({ kind: "message", data: message(CALL, 3) }, 20);
    session.send(3, RESULT, 20);
    expect(kinds(drain(session))).toEqual(["transmit RESULT", "frame"]);
    const late = concat([message(CANCEL, 3), message({ type: "CREDIT", credit: 1n }, 3)]);
    session.handleInput({ kind: "message", data: late }, 20);
    expect(drain(session)).toEqual([]);
  });

  it.each([
    { type: "HELLO", versions: [1n], codecs: ["cbor"] },
    { type: "PONG", data: NOTHING },
    { type: "CLOSE", code: 0n },
    CALL,
    LANE_OPEN,
  ] as Frame[])("refuses $type in send and queues nothing, since a session method sends it", (frame) => {
    const session = established();
    expect(encodeError(() => session.send(0, frame, 20)).kind).toBe("invalid_value");
    expect(drain(session)).toEqual([]);
    expect(session.ended).toBe(false);
  });

  it("closes with PROTOCOL_ERROR on each frame the server may not send on a stream kind (spec 5.6, 6.1, 9.2)", () => {
    const caps = ["server-calls", "streams", "channels", "presence", "datagrams", "lanes"];
    const fromServer = "SUBSCRIBED UNSUBSCRIBED PUBLICATION PRESENCE DATAGRAM DGRAM_BIND";
    const toServer = (session: ClientSession, frame: Frame) => {
      session.handleInput({ kind: "message", data: message(frame, 3) }, 20);
    };
    const kinds: [StreamKind | "new", number, (session: ClientSession) => unknown, string][] = [
      ["control", 0, () => {}, `PING PONG GOAWAY AUTH_RESULT AUTH_EXPIRING REQUEST_ERROR NOTIFY ${fromServer}`],
      ["client_call", 2, (session) => opened(session), "RESULT ERROR CREDIT"],
      ["client_lane", 2, (session) => opened(session, LANE_OPEN), ""],
      ["new", 3, () => {}, "CALL LANE_OPEN"],
      ["server_call", 3, (session) => toServer(session, CALL), "CANCEL CREDIT"],
      ["server_lane", 3, (session) => toServer(session, LANE_OPEN), "NOTIFY"],
    ];
    for (const [kind, stream, prepare, passes] of kinds) {
      for (const frame of EVERY_FRAME.filter(({ type }) => type !== "EXTENSION")) {
        const session = established({ caps }, grant(caps));
        prepare(session);
        drain(session);
        session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
        const outputs = drain(session);
        const passed = passes.split(" ").includes(frame.type);
        const refused = passed ? undefined : 4000 + CloseCode.PROTOCOL_ERROR;
        const expected = stream === 0 && frame.type === "CLOSE" ? 4000 + CloseCode.NORMAL : refused;
        expect(closeOf(outputs)?.code, `${frame.type} on ${kind}`).toBe(expected);
        const on = outputs.flatMap((output) => (output.kind === "frame" ? [output.on] : []));
        const opens = frame.type === "CALL" ? "server_call" : "server_lane";
        const kept = !passed || frame.type === "PING" || frame.type === "PONG";
        const handedOn = kept ? [] : [kind === "new" ? opens : kind];
        expect(on, `${frame.type} on ${kind}, handed on`).toEqual(handedOn);
      }
    }
  });

  it("ignores a non-opening frame on a call stream no longer open, whatever its direction (spec 6.1)", () => {
    const caps = ["server-calls"];
    const finishedClientCall = (session: ClientSession) => {
      opened(session);
      session.handleInput({ kind: "message", data: message(RESULT, 2) }, 20);
    };
    const finishedServerCall = (session: ClientSession) => {
      session.handleInput({ kind: "message", data: message(CALL, 1) }, 20);
      session.send(1, RESULT, 20);
    };
    const skippedServerId = (session: ClientSession) => {
      session.handleInput({ kind: "message", data: concat([message(CALL, 1), message(CALL, 5)]) }, 20);
    };
    const cases: [string, (session: ClientSession) => void, Frame, number][] = [
      ["CANCEL on finished client call 2", finishedClientCall, CANCEL, 2],
      ["RESULT again on finished client call 2", finishedClientCall, RESULT, 2],
      ["RESULT on finished server call 1", finishedServerCall, RESULT, 1],
      ["CANCEL on finished server call 1", finishedServerCall, CANCEL, 1],
      ["NOTIFY on skipped server ID 3", skippedServerId, NOTIFY, 3],
    ];
    for (const [name, prepare, frame, stream] of cases) {
      const session = established({ caps }, grant(caps));
      prepare(session);
      expect(closeOf(drain(session)), `${name}, before`).toBeUndefined();
      session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
      expect(drain(session), name).toEqual([]);
      expect(session.ended, name).toBe(false);
    }
  });

  it("keeps a call stream open until both halves close, or until RESULT or ERROR (spec 6.3)", () => {
    const caps = ["server-calls", "streams"];
    const END: Frame = { type: "END" };
    const CREDIT: Frame = { type: "CREDIT", credit: 1n };
    const receive = (session: ClientSession, frame: Frame, stream: number) => {
      session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
      return kinds(drain(session));
    };
    const serverStream = established({ caps }, grant(caps));
    opened(serverStream, { ...CALL, shape: 1n } as Frame);
    expect([receive(serverStream, ITEM, 2), receive(serverStream, END, 2)]).toEqual([["frame"], ["frame"]]);
    expect(receive(serverStream, CREDIT, 2), "after the callee's END").toEqual([]);
    const bidi = established({ caps }, grant(caps));
    const handle = opened(bidi, BIDI);
    expect(receive(bidi, END, 2)).toEqual(["frame"]);
    expect(receive(bidi, CREDIT, 2), "request half still open").toEqual(["frame"]);
    bidi.send(handle, END, 20);
    drain(bidi);
    expect(receive(bidi, CREDIT, 2), "both halves closed").toEqual([]);
    const cancelled = established({ caps }, grant(caps));
    cancelled.send(opened(cancelled, BIDI), CANCEL, 20);
    drain(cancelled);
    expect(receive(cancelled, END, 2)).toEqual(["frame"]);
    expect(receive(cancelled, CREDIT, 2), "CANCEL closed the request half").toEqual([]);
    const unary = established({ caps }, grant(caps));
    const call = opened(unary);
    unary.send(call, CANCEL, 20);
    drain(unary);
    expect(receive(unary, ERROR, 2), "a cancelled call waits for its ERROR").toEqual(["frame"]);
    expect(receive(unary, ERROR, 2)).toEqual([]);
    const clientStream = established({ caps }, grant(caps));
    expect(receive(clientStream, { ...CALL, shape: 2n } as Frame, 1)).toEqual(["frame"]);
    clientStream.send(1, RESULT, 20);
    drain(clientStream);
    expect(receive(clientStream, ITEM, 1), "RESULT completes a call whose request half is open").toEqual([]);
  });

  it("drops what the callee sends after the client's CANCEL until the shape's terminal frame (spec 6.3, 8.5)", () => {
    const caps = ["server-calls", "streams"];
    const callee: Frame[] = [ITEM, { type: "END" }, RESULT, ERROR, { type: "CREDIT", credit: 1n }];
    const delivered: [bigint, string][] = [
      [0n, "RESULT ERROR"],
      [1n, "END ERROR"],
      [2n, "RESULT ERROR"],
      [3n, "END ERROR"],
    ];
    for (const [shape, terminal] of delivered) {
      for (const frame of callee) {
        const session = established({ caps }, grant(caps));
        const call = opened(session, { ...CALL, shape } as Frame);
        session.send(call, CANCEL, 20);
        drain(session);
        session.handleInput({ kind: "message", data: message(frame, 2) }, 20);
        const expected = terminal.split(" ").includes(frame.type) ? ["frame"] : [];
        expect(kinds(drain(session)), `${frame.type} on cancelled shape ${shape}`).toEqual(expected);
      }
    }
  });

  it("closes with PROTOCOL_ERROR on a callee frame outside the shape of a call not cancelled (spec 6.3)", () => {
    const caps = ["server-calls", "streams"];
    const outside: [bigint, Frame][] = [
      [0n, ITEM],
      [0n, { type: "END" }],
      [1n, RESULT],
      [2n, { type: "END" }],
      [3n, RESULT],
    ];
    for (const [shape, frame] of outside) {
      const session = established({ caps }, grant(caps));
      opened(session, { ...CALL, shape } as Frame);
      session.handleInput({ kind: "message", data: message(frame, 2) }, 20);
      expect(closeOf(drain(session))?.code, `${frame.type} on shape ${shape}`).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("hands on the server's first CANCEL of a server call, also after its END, and drops a second (spec 8.5)", () => {
    const caps = ["server-calls", "streams"];
    const cases: [string, Frame, Frame[], string[][]][] = [
      ["unary", CALL, [CANCEL, CANCEL], [["frame"], []]],
      [
        "client-stream after END",
        { ...CALL, shape: 2n } as Frame,
        [{ type: "END" }, CANCEL, CANCEL],
        [["frame"], ["frame"], []],
      ],
    ];
    for (const [name, opening, frames, expected] of cases) {
      const session = established({ caps }, grant(caps));
      session.handleInput({ kind: "message", data: message(opening, 1) }, 20);
      drain(session);
      const seen = frames.map((frame) => {
        session.handleInput({ kind: "message", data: message(frame, 1) }, 20);
        return kinds(drain(session));
      });
      expect(seen, name).toEqual(expected);
    }
  });

  it("checks a frame's capability before its stream: PUBLICATION on a finished call (spec 7.10, 6.1)", () => {
    const publication: Frame = { type: "PUBLICATION", channel: "room", offset: 0n, data: NOTHING };
    for (const caps of [[], ["channels"]]) {
      const session = established({ caps }, grant(caps));
      opened(session);
      session.handleInput({ kind: "message", data: concat([message(RESULT, 2), message(publication, 2)]) }, 20);
      const expected = caps.length === 0 ? 4000 + CloseCode.PROTOCOL_ERROR : undefined;
      expect(closeOf(drain(session))?.code, caps.join(",")).toBe(expected);
    }
  });

  it("closes with PROTOCOL_ERROR on HELLO, CLOSE, PING or PONG on a finished call, and ignores GOAWAY there", () => {
    const frames: [Frame, number | undefined][] = [
      ...EVERY_FRAME.filter(({ type }) => ["HELLO", "CLOSE", "PING", "PONG"].includes(type)).map(
        (frame): [Frame, number] => [frame, 4000 + CloseCode.PROTOCOL_ERROR],
      ),
      [{ type: "GOAWAY", code: 1n, msg: "bye" }, undefined],
    ];
    for (const [frame, code] of frames) {
      const session = established();
      opened(session);
      session.handleInput({ kind: "message", data: concat([message(RESULT, 2), message(frame, 2)]) }, 20);
      expect(closeOf(drain(session))?.code, frame.type).toBe(code);
    }
  });

  it("closes with PROTOCOL_ERROR on an opening frame for a call stream no longer open (spec 6.1)", () => {
    const caps = ["server-calls"];
    const session = established({ caps }, grant(caps));
    session.handleInput({ kind: "message", data: message(CALL, 1) }, 20);
    session.send(1, RESULT, 20);
    drain(session);
    session.handleInput({ kind: "message", data: message(CALL, 1) }, 20);
    expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("closes with PROTOCOL_ERROR on a server opening frame at or below its highest ID, or on 2 (spec 6.1)", () => {
    const caps = ["server-calls", "lanes"];
    const sequences: [string, [Frame, number][]][] = [
      ["LANE_OPEN on 1 after a CALL on 3", [[CALL, 3], [LANE_OPEN, 1]]],
      ["a CALL on 3 after LANE_OPEN on 3", [[LANE_OPEN, 3], [CALL, 3]]],
      ["LANE_OPEN on 3 after a CALL on 3", [[CALL, 3], [LANE_OPEN, 3]]],
      ["LANE_OPEN on the client's stream 2", [[LANE_OPEN, 2]]],
      ["a CALL on the client's stream 2", [[CALL, 2]]],
      ["a NOTIFY on 5 above the highest, 3", [[CALL, 3], [NOTIFY, 5]]],
    ];
    for (const [name, frames] of sequences) {
      const session = withStream(established({ caps }, grant(caps)));
      const opened = frames.slice(0, -1).map(([frame, stream]) => message(frame, stream));
      for (const data of opened) session.handleInput({ kind: "message", data }, 20);
      expect(closeOf(drain(session)), `${name}, before`).toBeUndefined();
      const [last, stream] = frames.at(-1) as [Frame, number];
      session.handleInput({ kind: "message", data: message(last, stream) }, 20);
      expect(closeOf(drain(session))?.code, name).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("sends nothing on a lane the server opened, and on a server call stream still sends the callee's frames", () => {
    const caps = ["lanes", "server-calls"];
    const session = established({ caps }, grant(caps));
    session.handleInput({ kind: "message", data: concat([message(LANE_OPEN, 3), message(CALL, 5)]) }, 20);
    expect(kinds(drain(session))).toEqual(["frame", "frame"]);
    const verdicts = EVERY_FRAME.map((frame) => `${frame.type} ${encodeError(() => session.send(3, frame, 20)).kind}`);
    expect(verdicts).toEqual(EVERY_FRAME.map(({ type }) => `${type} invalid_value`));
    session.send(5, RESULT, 20);
    expect(typesOnStreams(drain(session))).toEqual([[5, "RESULT"]]);
  });

  it("refuses a DGRAM_BIND for a key the client bound, or past 256 keys, and queues nothing (spec 11.2)", () => {
    const caps = ["datagrams"];
    const bind = (key: bigint): Frame => ({ type: "DGRAM_BIND", key, name: "pos" });
    const bound = (count: number) => (session: ClientSession) => {
      for (let key = 0; key < count; key++) session.send(0, bind(BigInt(key)), 20);
      drain(session);
    };
    const queued = (session: ClientSession) => session.send(0, bind(0n), 20);
    const cases: [string, (session: ClientSession) => void, bigint, string][] = [
      ["key 7, first", bound(0), 7n, "sent"],
      ["key 2^62 - 1, first", bound(0), 2n ** 62n - 1n, "sent"],
      ["key 0 again", bound(1), 0n, "invalid_value"],
      ["key 0 again while its first DGRAM_BIND is queued", queued, 0n, "invalid_value"],
      ["the 256th key", bound(255), 1000n, "sent"],
      ["the 257th key", bound(256), 1000n, "invalid_value"],
    ];
    for (const [name, before, key, expected] of cases) {
      const session = established({ caps }, grant(caps));
      before(session);
      let verdict = "sent";
      try {
        session.send(0, bind(key), 20);
      } catch (error) {
        verdict = (error as { kind?: string }).kind ?? String(error);
      }
      const sent = typesOnStreams(drain(session)).filter(([, type]) => type === "DGRAM_BIND").length;
      const queuedBefore = name.includes("queued") ? 1 : 0;
      expect([verdict, sent], name).toEqual([expected, queuedBefore + (expected === "sent" ? 1 : 0)]);
    }
  });

  it("refuses a DATAGRAM above the server's max_dgram as a WebTransport payload (spec 11.3, 11.4)", () => {
    const caps = ["datagrams"];
    const limits = { ...welcome().limits, maxDgram: 1100n };
    const datagram = (key: bigint, seq: bigint, size: number): Frame => ({
      type: "DATAGRAM",
      key,
      seq,
      data: new Uint8Array(size),
    });
    const cases: [string, Frame, string][] = [
      ["1-byte key and seq, at the limit", datagram(1n, 1n, 1097), "sent"],
      ["1-byte key and seq, one byte over", datagram(1n, 1n, 1098), "invalid_value"],
      ["2-byte key, at the limit", datagram(64n, 1n, 1096), "sent"],
      ["2-byte key, one byte over", datagram(64n, 1n, 1097), "invalid_value"],
      ["4-byte seq, at the limit", datagram(1n, 2n ** 14n, 1094), "sent"],
      ["4-byte seq, one byte over", datagram(1n, 2n ** 14n, 1095), "invalid_value"],
    ];
    for (const [name, frame, expected] of cases) {
      const session = established({ caps }, { ...grant(caps), limits });
      let verdict = "sent";
      try {
        session.send(0, frame, 20);
      } catch (error) {
        verdict = (error as { kind?: string }).kind ?? String(error);
      }
      const sent = typesOnStreams(drain(session)).filter(([, type]) => type === "DATAGRAM").length;
      expect([verdict, sent], name).toEqual([expected, expected === "sent" ? 1 : 0]);
    }
  });

  it("does not establish on a WELCOME without max_dgram, so every DATAGRAM has the server's limit (spec 7.2)", () => {
    const raw = toRawFrame(welcome());
    const isKey = (item: { kind: string; value?: unknown }, key: bigint) => item.kind === "uint" && item.value === key;
    const header = (decodeHeader(raw.header) ?? []).map(([key, item]) =>
      isKey(key, 21n) && item.kind === "map"
        ? ([key, { ...item, entries: item.entries.filter(([inner]) => !isKey(inner, 51n)) }] as const)
        : ([key, item] as const),
    );
    const lacking = encodeMessages([{ stream: 0, frame: { ...raw, header: encodeHeader(header) } }])[0] as Uint8Array;
    const session = new ClientSession({}, 0);
    session.handleInput({ kind: "open" }, 0);
    drain(session);
    session.handleInput({ kind: "message", data: lacking }, 10);
    const outputs = drain(session);
    const established = kinds(outputs).includes("established");
    expect([established, closeOf(outputs)?.code]).toEqual([false, 4000 + CloseCode.PROTOCOL_ERROR]);
  });

  it("refuses a datagram key or seq no varint holds, before it uses up a binding (spec 5.1, 11.2, 11.3)", () => {
    const caps = ["datagrams"];
    const bind = (key: bigint): Frame => ({ type: "DGRAM_BIND", key, name: "pos" });
    const session = established({ caps }, grant(caps));
    const kind = (f: () => void) => {
      try {
        f();
        return "sent";
      } catch (error) {
        return (error as { kind?: string }).kind ?? String(error);
      }
    };
    const top = 2n ** 62n - 1n;
    const verdicts = [
      kind(() => session.send(0, bind(top), 20)),
      kind(() => session.send(0, bind(2n ** 62n), 20)),
      kind(() => session.send(0, bind(2n ** 64n - 1n), 20)),
      kind(() => session.send(0, { type: "DATAGRAM", key: 1n, seq: 2n ** 62n, data: NOTHING }, 20)),
      kind(() => session.send(0, { type: "DATAGRAM", key: 2n ** 62n, seq: 1n, data: NOTHING }, 20)),
    ];
    expect(verdicts).toEqual(["sent", "invalid_value", "invalid_value", "invalid_value", "invalid_value"]);
    const more = Array.from({ length: 255 }, (_, key) => kind(() => session.send(0, bind(BigInt(key)), 20)));
    expect(more.every((verdict) => verdict === "sent")).toBe(true);
    expect(kind(() => session.send(0, bind(1000n), 20))).toBe("invalid_value");
    const sent = typesOnStreams(drain(session)).filter(([, type]) => type === "DGRAM_BIND").length;
    expect(sent).toBe(256);
  });

  it("takes a server DGRAM_BIND for a key the client bound: keys count per direction (spec 11.2)", () => {
    const caps = ["datagrams"];
    const session = established({ caps }, grant(caps));
    session.send(0, { type: "DGRAM_BIND", key: 1n, name: "pos" }, 20);
    drain(session);
    session.handleInput({ kind: "message", data: message({ type: "DGRAM_BIND", key: 1n, name: "pos" }) }, 20);
    expect(kinds(drain(session))).toEqual(["frame"]);
  });

  it("refuses to open lane 0, 17 or a lane the client holds, and reopens a withdrawn one (spec 9.2)", () => {
    const caps = ["lanes"];
    const lane = (number: bigint): Frame => ({ type: "LANE_OPEN", lane: number });
    const withdrawn = (session: ClientSession) => void session.withdraw(session.open(lane(1n), 20));
    const cases: [string, (session: ClientSession) => void, bigint, string, number][] = [
      ["lane 0", () => undefined, 0n, "invalid_value", 0],
      ["lane 17", () => undefined, 17n, "invalid_value", 0],
      ["lane 1 while its LANE_OPEN is queued", (session) => void session.open(lane(1n), 20), 1n, "invalid_value", 1],
      ["lane 1 once its LANE_OPEN left", (session) => void opened(session, lane(1n)), 1n, "invalid_value", 0],
      ["lane 1 after its LANE_OPEN was withdrawn", withdrawn, 1n, "queued", 1],
      ["lane 2 beside lane 1", (session) => void opened(session, lane(1n)), 2n, "queued", 1],
      ["lane 16", () => undefined, 16n, "queued", 1],
    ];
    for (const [name, before, number, expected, leaving] of cases) {
      const session = established({ caps }, grant(caps));
      before(session);
      let verdict = "queued";
      try {
        session.open(lane(number), 20);
      } catch (error) {
        verdict = (error as { kind?: string }).kind ?? String(error);
      }
      const left = typesOnStreams(drain(session)).filter(([, type]) => type === "LANE_OPEN").length;
      expect([verdict, left], name).toEqual([expected, leaving]);
    }
  });

  it("keeps the server's lanes and the client's apart: either opens a number the other holds (spec 9.2)", () => {
    const caps = ["lanes"];
    const session = established({ caps }, grant(caps));
    opened(session, LANE_OPEN);
    session.handleInput({ kind: "message", data: message(LANE_OPEN, 1) }, 20);
    expect(kinds(drain(session))).toEqual(["frame"]);
    session.handleInput({ kind: "message", data: message({ type: "LANE_OPEN", lane: 2n }, 3) }, 20);
    expect(kinds(drain(session))).toEqual(["frame"]);
    session.open({ type: "LANE_OPEN", lane: 2n }, 20);
    expect(typesOnStreams(drain(session))).toEqual([[4, "LANE_OPEN"]]);
  });

  it("closes with PROTOCOL_ERROR on a LANE_OPEN for lane 0 or 17, an open lane or a lane stream (spec 9.2)", () => {
    const caps = ["lanes"];
    const cases: [string, [number, bigint][]][] = [
      ["lane 0", [[3, 0n]]],
      ["lane 17", [[3, 17n]]],
      ["lane 1 twice", [[3, 1n], [5, 1n]]],
      ["a second LANE_OPEN on stream 3", [[3, 1n], [3, 2n]]],
    ];
    for (const [name, opens] of cases) {
      const session = established({ caps }, grant(caps));
      for (const [stream, lane] of opens) {
        session.handleInput({ kind: "message", data: message({ type: "LANE_OPEN", lane }, stream) }, 20);
      }
      expect(closeOf(drain(session))?.code, name).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
    const session = established({ caps }, grant(caps));
    for (let lane = 1; lane <= 16; lane++) {
      const open: Frame = { type: "LANE_OPEN", lane: BigInt(lane) };
      session.handleInput({ kind: "message", data: message(open, 2 * lane + 1) }, 20);
    }
    expect(kinds(drain(session))).toEqual(Array.from({ length: 16 }, () => "frame"));
  });

  it("sends a CREDIT held on a queued bidirectional CALL behind it and behind an earlier PING (spec 6.6)", () => {
    const session = established();
    const stream = session.open(BIDI, 20);
    session.send(stream, { type: "CREDIT", credit: 65_536n }, 20);
    session.send(0, { type: "PING", data: new Uint8Array(0) }, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [0, "PING"],
      [2, "CALL"],
      [2, "CREDIT"],
    ]);
  });

  it("opens a stream with CALL or LANE_OPEN only (spec 6.1)", () => {
    const session = established();
    for (const frame of [CANCEL, NOTIFY, ITEM, RESULT]) {
      expect(encodeError(() => session.open(frame, 20)).kind, frame.type).toBe("invalid_value");
    }
    expect(drain(session)).toEqual([]);
    const lane = session.open(LANE_OPEN, 20);
    expect(typesOnStreams(drain(session))).toEqual([[2, "LANE_OPEN"]]);
    expect(lane.id).toBe(2);
  });

  it("sends a RESULT and an ERROR answering server calls before CALLs and a NOTIFY queued earlier (spec 6.6)", () => {
    const session = servingCalls(3, 5);
    session.open(CALL, 20);
    session.send(0, NOTIFY, 20);
    session.open(CALL, 20);
    session.send(3, RESULT, 20);
    session.send(5, ERROR, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [3, "RESULT"],
      [5, "ERROR"],
      [0, "NOTIFY"],
      [2, "CALL"],
      [4, "CALL"],
    ]);
  });

  it("sends a CANCEL before the CALLs and the NOTIFY queued earlier (spec 6.6)", () => {
    const session = established();
    const left = opened(session);
    session.open(CALL, 20);
    session.send(0, NOTIFY, 20);
    session.send(left, CANCEL, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [2, "CANCEL"],
      [0, "NOTIFY"],
      [4, "CALL"],
    ]);
  });

  it("sends a NOTIFY queued after a CALL before it (spec 6.6)", () => {
    const session = established();
    session.open(CALL, 20);
    session.send(0, NOTIFY, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [0, "NOTIFY"],
      [2, "CALL"],
    ]);
  });

  it("sends each frame type the client sends through send and open in its spec 6.6 class", () => {
    const session = servingCalls(3, 5);
    const left = opened(session, BIDI);
    const ending = opened(session, BIDI);
    const cancelling = opened(session, BIDI);
    const handles = { left, ending, cancelling };
    const empty = new Uint8Array(0);
    const table: [number, number | keyof typeof handles | "open", Frame][] = [
      [1, 0, { type: "PING", data: empty }],
      [2, "ending", { type: "END" } as Frame],
      [2, "cancelling", CANCEL],
      [2, "left", { type: "CREDIT", credit: 65_536n }],
      [2, 3, RESULT],
      [2, 5, ERROR],
      [2, 0, { type: "ACK", ack: new Map([[1n, 1n]]) }],
      [3, 0, NOTIFY],
      [3, 0, { type: "AUTH_REFRESH", rid: 1n, auth: { scheme: "bearer", token: "t" } }],
      [3, 0, { type: "SUBSCRIBE", rid: 2n, channel: "room", data: empty }],
      [3, 0, { type: "UNSUBSCRIBE", rid: 3n, channel: "room" }],
      [3, 0, { type: "DGRAM_BIND", key: 1n, name: "pos" }],
      [3, 0, { type: "EXTENSION", frameType: 0x80, header: Uint8Array.of(0xa0), data: empty }],
      [3, "open", LANE_OPEN],
      [4, "open", CALL],
      [4, "left", ITEM],
      [5, 0, { type: "DATAGRAM", key: 1n, seq: 1n, data: empty }],
    ];
    const streams = new Map<Frame, StreamHandle>();
    for (const [, stream, frame] of [...table].sort(([a], [b]) => b - a)) {
      if (stream === "open") streams.set(frame, session.open(frame, 20));
      else session.send(typeof stream === "string" ? handles[stream] : stream, frame, 20);
    }
    const out = typesOnStreams(drain(session));
    const streamOf = (stream: number | keyof typeof handles | "open", frame: Frame) =>
      stream === "open" ? streams.get(frame)?.id : typeof stream === "string" ? handles[stream].id : stream;
    expect(out).toEqual(table.map(([, stream, frame]) => [streamOf(stream, frame), frame.type]));
  });

  it("keeps the order frames were queued in within each priority class", () => {
    const session = servingCalls(3, 5, 7);
    session.open(CALL, 20);
    session.send(3, RESULT, 20);
    session.send(0, { ...NOTIFY, method: "chat/first" } as Frame, 20);
    session.open(CALL, 20);
    session.send(5, ERROR, 20);
    session.send(0, { ...NOTIFY, method: "chat/second" } as Frame, 20);
    session.send(7, RESULT, 20);
    const frames = sentOnStreams(drain(session));
    expect(frames.map(({ stream, frame }) => [stream, frame.type === "NOTIFY" ? frame.method : frame.type])).toEqual([
      [3, "RESULT"],
      [5, "ERROR"],
      [7, "RESULT"],
      [0, "chat/first"],
      [0, "chat/second"],
      [2, "CALL"],
      [4, "CALL"],
    ]);
  });

  it("gives the first ID to a LANE_OPEN queued after a CALL, since it leaves first (spec 6.1, 6.6)", () => {
    const session = established();
    const call = session.open(CALL, 20);
    const lane = session.open(LANE_OPEN, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [2, "LANE_OPEN"],
      [4, "CALL"],
    ]);
    expect([lane.id, call.id, session.lastStream]).toEqual([2, 4, 4]);
  });

  it("sends a frame on a stream after the stream's opening frame, whatever its class (spec 6.1)", () => {
    const session = servingCalls(3);
    const call = session.open(CALL, 20);
    session.send(call, CANCEL, 20);
    session.send(3, RESULT, 20);
    expect(typesOnStreams(drain(session))).toEqual([
      [3, "RESULT"],
      [2, "CALL"],
      [2, "CANCEL"],
    ]);
  });

  it("polls past a withdrawn CALL to a NOTIFY and a RESULT queued behind it", () => {
    const session = servingCalls(3);
    const taken = session.open(CALL, 20);
    session.send(0, NOTIFY, 20);
    session.send(3, RESULT, 20);
    session.withdraw(taken);
    expect(typesOnStreams(drain(session))).toEqual([
      [3, "RESULT"],
      [0, "NOTIFY"],
    ]);
    expect(session.lastStream).toBe(0);
  });

  it("sends no PONG for a PING read in the message that carries the server's CLOSE (spec 4.1)", () => {
    const session = established();
    const data = concat([message({ type: "PING", data: Uint8Array.of(7) }), message({ type: "CLOSE", code: 0n })]);
    session.handleInput({ kind: "message", data }, 20);
    expect(kinds(drain(session))).toEqual(["close_transport", "ended"]);
  });

  it("sends no PING or PONG still queued when the server closes", () => {
    const session = established();
    session.handleInput({ kind: "message", data: message({ type: "PING", data: Uint8Array.of(7) }) }, 20);
    session.handleInput({ kind: "timeout" }, 20 + HB);
    session.handleInput({ kind: "message", data: message({ type: "CLOSE", code: 0n }) }, 21 + HB);
    expect(kinds(drain(session))).toEqual(["close_transport", "ended"]);
  });

  it("sends no PING or PONG still queued when the transport is lost", () => {
    const session = established();
    session.handleInput({ kind: "message", data: message({ type: "PING", data: Uint8Array.of(7) }) }, 20);
    session.handleInput({ kind: "timeout" }, 20 + HB);
    session.handleInput({ kind: "transport_closed", code: 1006 }, 21 + HB);
    expect(kinds(drain(session))).toEqual(["ended"]);
  });

  it("reports a WELCOME whose message ends with a PING and the server's CLOSE, and sends no PONG", () => {
    const session = new ClientSession({ contract: CONTRACT }, 0);
    session.handleInput({ kind: "open" }, 0);
    drain(session);
    const data = concat([
      message(welcome({ contract: new Uint8Array(32).fill(9) })),
      message({ type: "PING", data: Uint8Array.of(7) }),
      message({ type: "CLOSE", code: 0n }),
    ]);
    session.handleInput({ kind: "message", data }, 1);
    expect(kinds(drain(session))).toEqual(["contract_mismatch", "established", "close_transport", "ended"]);
  });

  it("sends a PONG queued before a protocol error ahead of its CLOSE, as on any local close (spec 6.6)", () => {
    const session = established();
    const data = concat([message({ type: "PING", data: Uint8Array.of(7) }), message(welcome())]);
    session.handleInput({ kind: "message", data }, 20);
    const out = drain(session);
    expect(kinds(out)).toEqual(["transmit PONG", "transmit CLOSE", "close_transport", "ended"]);
    expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("keeps a PONG queued before a close ahead of the CLOSE, both of the first priority class (spec 6.6)", () => {
    const session = servingCalls(3);
    session.send(3, RESULT, 20);
    session.handleInput({ kind: "message", data: message({ type: "PING", data: Uint8Array.of(7) }) }, 20);
    session.close(CloseCode.NORMAL, undefined, 21);
    expect(kinds(drain(session))).toEqual(["transmit PONG", "transmit CLOSE", "close_transport", "ended"]);
  });

  it("warns on a contract mismatch only when both fingerprints are known and differ", () => {
    const other = new Uint8Array(32).fill(9);
    const cases: [Uint8Array | undefined, Uint8Array | undefined, boolean][] = [
      [CONTRACT, other, true],
      [CONTRACT, CONTRACT, false],
      [CONTRACT, undefined, false],
      [undefined, other, false],
    ];
    for (const [local, remote, mismatch] of cases) {
      const session = new ClientSession(local === undefined ? {} : { contract: local }, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      const fields = remote === undefined ? {} : { contract: remote };
      session.handleInput({ kind: "message", data: message(welcome(fields)) }, 1);
      const out = drain(session);
      expect(kinds(out)).toEqual(mismatch ? ["contract_mismatch", "established"] : ["established"]);
    }
  });

  it("closes with PROTOCOL_ERROR on a WELCOME it cannot use or a frame out of place", () => {
    const bad: [Frame, number][] = [
      [welcome({ version: 2n }), 0],
      [welcome({ codec: "json" }), 0],
      [{ type: "PING", data: new Uint8Array(0) }, 0],
      [welcome(), 2],
    ];
    for (const [frame, stream] of bad) {
      const session = new ClientSession({}, 0);
      session.handleInput({ kind: "open" }, 0);
      drain(session);
      session.handleInput({ kind: "message", data: message(frame, stream) }, 1);
      expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
    const again = established();
    again.handleInput({ kind: "message", data: message(welcome()) }, 20);
    expect(closeOf(drain(again))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("passes LANE_OPEN on a lane stream to the call layer when lanes are granted", () => {
    const session = established({ caps: ["lanes"] }, { caps: ["lanes"] });
    session.handleInput({ kind: "message", data: message({ type: "LANE_OPEN", lane: 1n }, 3) }, 20);
    expect(kinds(drain(session))).toEqual(["frame"]);
  });

  it("ignores extension frames on any stream", () => {
    for (const stream of [0, 2, 3]) {
      const session = established();
      const header = new Uint8Array(0);
      const extension: Frame = { type: "EXTENSION", frameType: 0x80, header, data: Uint8Array.of(1) };
      session.handleInput({ kind: "message", data: message(extension, stream) }, 20);
      expect(drain(session), String(stream)).toEqual([]);
    }
  });

  it("checks WELCOME against the HELLO it sent, whatever the caller changes later", () => {
    const codecs = ["cbor"] as ("cbor" | "json")[];
    const caps = ["channels"];
    const session = new ClientSession({ codecs, caps }, 0);
    codecs.push("json");
    caps.push("resume");
    session.handleInput({ kind: "open" }, 0);
    const [hello] = sent(drain(session));
    expect(hello).toMatchObject({ codecs: ["cbor"], caps: ["channels"] });
    session.handleInput({ kind: "message", data: message(welcome({ codec: "json" })) }, 1);
    expect(closeOf(drain(session))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("puts PONG ahead of the outputs not yet polled, and a close drops only those", () => {
    const session = withStream(established());
    const credit: Frame = { type: "CREDIT", credit: 1n };
    const ping: Frame = { type: "PING", data: Uint8Array.of(1) };
    const three = concat([message(credit, 2), message(credit, 2), message(credit, 2)]);
    session.handleInput({ kind: "message", data: three }, 20);
    expect(session.pollOutput()?.kind).toBe("frame");
    session.handleInput({ kind: "message", data: message(ping) }, 21);
    expect(kinds(drain(session))).toEqual(["transmit PONG", "frame", "frame"]);
    session.handleInput({ kind: "message", data: concat([message(credit, 2), message(credit, 2), message(ping)]) }, 22);
    expect(kinds([session.pollOutput() as SessionOutput])).toEqual(["transmit PONG"]);
    session.close(CloseCode.NORMAL, undefined, 23);
    expect(kinds(drain(session))).toEqual(["transmit CLOSE", "close_transport", "ended"]);
  });

  it("polls PONG first, then the frames sent, then the frames received", () => {
    const session = withStream(servingCalls(3));
    const credit: Frame = { type: "CREDIT", credit: 1n };
    const ping: Frame = { type: "PING", data: Uint8Array.of(1) };
    session.handleInput({ kind: "message", data: concat([message(credit, 2), message(credit, 2)]) }, 20);
    expect(session.pollOutput()?.kind).toBe("frame");
    session.send(3, RESULT, 21);
    session.handleInput({ kind: "message", data: message(ping) }, 21);
    expect(kinds(drain(session))).toEqual(["transmit PONG", "transmit RESULT", "frame"]);
  });

  it("answers n PINGs behind n received frames first, in order, with work linear in n", () => {
    const n = 2000;
    const session = withStream(established());
    const credit: Frame = { type: "CREDIT", credit: 1n };
    const pings = Array.from({ length: n }, (_, i) => message({ type: "PING", data: Uint8Array.of(i >> 8, i & 255) }));
    const data = concat([...Array.from({ length: n }, () => message(credit, 2)), ...pings]);
    const splice = Array.prototype.splice;
    let moved = 0;
    const spy = vi.spyOn(Array.prototype, "splice").mockImplementation(function (this: unknown[], ...args: unknown[]) {
      const start = Math.min(Number(args[0]), this.length);
      const removed = Math.min(Number(args[1] ?? this.length - start), this.length - start);
      moved += this.length - start - removed;
      return splice.apply(this, args as [number, number, ...unknown[]]);
    });
    let out: SessionOutput[];
    try {
      session.handleInput({ kind: "message", data }, 20);
      out = drain(session);
    } finally {
      spy.mockRestore();
    }
    const index = (f: Frame) => (f.type === "PONG" ? (f.data[0] as number) * 256 + (f.data[1] as number) : -1);
    expect(sent(out.slice(0, n)).map(index)).toEqual(Array.from({ length: n }, (_, i) => i));
    expect(out.slice(n).every((o) => o.kind === "frame")).toBe(true);
    expect(moved).toBeLessThanOrEqual(4 * n);
  });

  it("polls every output of a message of 50000 frames", () => {
    const session = withStream(established());
    const frames = Array.from({ length: 50_000 }, () => message({ type: "CREDIT", credit: 1n }, 2));
    session.handleInput({ kind: "message", data: concat(frames) }, 20);
    expect(drain(session).length).toBe(50_000);
  }, 60_000);

  it("closes with PROTOCOL_ERROR on a frame for a client stream above the highest opened when it arrives (6.1)", () => {
    for (const queued of [false, true]) {
      const session = established();
      if (queued) session.open(CALL, 20);
      const goaway = message({ type: "GOAWAY", code: 7n, msg: "bye" });
      const answer = message(RESULT, 2);
      session.handleInput({ kind: "message", data: concat([goaway, answer]) }, 21);
      const out = drain(session);
      expect(kinds(out), String(queued)).toEqual(["transmit CLOSE", "close_transport", "ended"]);
      expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    }
  });

  it("hands other frames to the call layer", () => {
    const session = withStream(established());
    const credit: Frame = { type: "CREDIT", credit: 1n };
    session.handleInput({ kind: "message", data: message(credit, 2) }, 20);
    const frame = decodeFrame(toRawFrame(credit));
    expect(drain(session)).toEqual([{ kind: "frame", stream: 2, frame, on: "client_call" }]);
  });

  it("opens even stream IDs from 2, takes none for a refused frame, and sends only once established", () => {
    expect(encodeError(() => new ClientSession({}, 0).open(CALL, 0)).kind).toBe("invalid_value");
    expect(encodeError(() => new ClientSession({}, 0).send(0, NOTIFY, 0)).kind).toBe("invalid_value");
    const session = established();
    const big = { ...CALL, meta: new Map([["k", "x".repeat(17_000)]]) } as Frame;
    expect(encodeError(() => session.open(big, 20)).kind).toBe("frame_too_large");
    const streams = [session.open(CALL, 20), session.open(CALL, 20), session.open(CALL, 20)];
    expect([streams.map((stream) => stream.id), session.lastStream]).toEqual([[undefined, undefined, undefined], 0]);
    drain(session);
    expect([streams.map((stream) => stream.id), session.lastStream]).toEqual([[2, 4, 6], 6]);
  });

  it("leaves room to open a stream only while an even ID up to 2^53 - 1 is left for it and those queued", () => {
    const last = Number.MAX_SAFE_INTEGER - 1;
    expect([idSpaceLeft(last - 2, 0), idSpaceLeft(last, 0)]).toEqual([true, false]);
    expect([idSpaceLeft(last - 4, 1), idSpaceLeft(last - 2, 1)]).toEqual([true, false]);
    const queued = [idSpaceLeft(last - 2000, 999), idSpaceLeft(last - 2000, 1000)];
    expect([idSpaceLeft(0, 0), ...queued]).toEqual([true, true, false]);
  });

  it("holds sent frames to the server's max_frame, up to its 2^31 ceiling, and to 16 KiB of header", () => {
    const limits = { maxCalls: 1n, maxSubs: 1n, maxDgram: 1n, window: 65_536n };
    const small = established({}, { limits: { ...limits, maxFrame: 65_536n } });
    const big = { type: "ITEM", data: new Uint8Array(70_000) } as Frame;
    expect(encodeError(() => small.send(opened(small, BIDI), big, 20)).kind).toBe("frame_too_large");
    const huge = established({}, { limits: { ...limits, maxFrame: MAX_FRAME_CEILING } });
    const stream = opened(huge, BIDI);
    huge.send(stream, big, 20);
    expect(sent(drain(huge))).toHaveLength(1);
    const meta = new Map([["k", "x".repeat(17_000)]]);
    expect(encodeError(() => huge.send(stream, { type: "END", meta } as Frame, 20)).kind).toBe("frame_too_large");
  });

  it("holds sent headers to 16 KiB even when the exported default header limits are changed", () => {
    const defaults = DEFAULT_HEADER_LIMITS as { maxSize: number };
    const big = { ...CALL, meta: new Map([["k", "x".repeat(17_000)]]) } as Frame;
    for (const changed of [Number.NaN, Number.POSITIVE_INFINITY, 1e9]) {
      const session = established();
      defaults.maxSize = changed;
      try {
        expect(encodeError(() => session.open(big, 20)).kind, `${changed}`).toBe("frame_too_large");
      } finally {
        defaults.maxSize = 16_384;
      }
    }
  });

  describe("openCalls", () => {
    it("is 0 on an established session", () => {
      expect(established().openCalls).toBe(0);
    });

    it("counts a client call once its CALL has left and not before", () => {
      const session = established();
      session.open(CALL, 20);
      expect(session.openCalls).toBe(0);
      drain(session);
      expect(session.openCalls).toBe(1);
    });

    it("takes a client call back when the server's RESULT completes it", () => {
      const session = established();
      opened(session);
      expect(session.openCalls).toBe(1);
      session.handleInput({ kind: "message", data: message(RESULT, 2) }, 20);
      drain(session);
      expect(session.openCalls).toBe(0);
    });

    it("counts a server call and takes it back when the client's RESULT completes it", () => {
      const session = servingCalls(3);
      expect(session.openCalls).toBe(1);
      session.send(3, RESULT, 20);
      drain(session);
      expect(session.openCalls).toBe(0);
    });

    it("never counts a call withdrawn before its CALL left", () => {
      const session = established();
      expect(session.withdraw(session.open(CALL, 20))).toBe(true);
      drain(session);
      expect(session.openCalls).toBe(0);
    });

    it("keeps the count an ended session ended with", () => {
      const session = established();
      opened(session);
      session.handleInput({ kind: "transport_closed", code: 1006 }, 20);
      drain(session);
      expect(session.ended).toBe(true);
      expect(session.openCalls).toBe(1);
    });
  });
});

describe("receive window (spec 6.4)", () => {
  const caps = ["server-calls", "streams"];
  const SERVER_STREAM = { ...CALL, shape: 1n } as Frame;
  const SMALL = { window: 65_536n, maxFrame: 131_072n };

  function item(bytes: number): Frame {
    return { type: "ITEM", data: new Uint8Array(bytes) };
  }

  function receive(session: ClientSession, frames: readonly Frame[], stream = 2): SessionOutput[] {
    for (const frame of frames) session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
    return drain(session);
  }

  function streaming(limits: SessionOptions["limits"] = SMALL, opening: Frame = SERVER_STREAM) {
    const session = established({ caps, limits }, grant(caps));
    return { session, stream: opened(session, opening) };
  }

  it.each([
    ["the defaults", undefined, 1_048_575],
    ["a window above max_frame", { window: 200_000n, maxFrame: 65_536n }, 200_000],
    ["a max_frame above the window", { window: 65_536n, maxFrame: 300_000n }, 299_999],
  ])("tells the starting credit of a stream toward the client for %s", (_, limits, credit) => {
    expect(new ClientSession({ limits }, 0).startingCredit).toBe(credit);
  });

  it("starts at max(window, max_frame - 1), so a first ITEM above window is taken", () => {
    const { session } = streaming();
    expect(kinds(receive(session, [item(102_400), item(28_671)]))).toEqual(["frame", "frame"]);
    expect(session.ended).toBe(false);
    expect(closeOf(receive(session, [item(1)]))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("closes with PROTOCOL_ERROR on an ITEM one byte past what is left, before handing it on", () => {
    const { session } = streaming();
    const out = receive(session, [item(102_400), item(28_672)]);
    expect(kinds(out)).toEqual(["transmit CLOSE", "close_transport", "ended"]);
    expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("uses window when it is above max_frame - 1", () => {
    const { session } = streaming({ window: 2_097_152n });
    expect(kinds(receive(session, [item(1_048_575), item(1_048_575), item(2)]))).toEqual(["frame", "frame", "frame"]);
    expect(closeOf(receive(session, [item(1)]))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("defaults to window 256 KiB and the default max_frame, 1048575 bytes", () => {
    const { session } = streaming({});
    expect(kinds(receive(session, [item(1_000_000), item(48_575)]))).toEqual(["frame", "frame"]);
    expect(closeOf(receive(session, [item(1)]))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("takes back what each CREDIT the client sends grants, on its stream only", () => {
    const { session, stream } = streaming();
    const other = opened(session, SERVER_STREAM);
    receive(session, [item(131_071)]);
    receive(session, [item(131_071)], 4);
    session.send(stream, { type: "CREDIT", credit: 1_000n }, 20);
    drain(session);
    expect(kinds(receive(session, [item(1_000)]))).toEqual(["frame"]);
    expect(other.id).toBe(4);
    expect(closeOf(receive(session, [item(1)], 4))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("closes when the stream's credit is used up again after a CREDIT", () => {
    const { session, stream } = streaming();
    receive(session, [item(131_071)]);
    session.send(stream, { type: "CREDIT", credit: 10n }, 20);
    drain(session);
    expect(closeOf(receive(session, [item(11)]))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("refuses a CREDIT raising the stream's window past 2^31 - 1, which the server closes for", () => {
    const { session, stream } = streaming();
    session.send(stream, { type: "CREDIT", credit: MAX_WINDOW - 131_071n }, 20);
    drain(session);
    const past = { type: "CREDIT", credit: 1n } as Frame;
    expect(encodeError(() => session.send(stream, past, 20)).kind).toBe("invalid_value");
    expect(drain(session)).toEqual([]);
    expect(kinds(receive(session, [item(131_071)]))).toEqual(["frame"]);
    const back = { type: "CREDIT", credit: 131_071n } as Frame;
    session.send(stream, back, 20);
    expect(sent(drain(session))).toEqual([back]);
    expect(encodeError(() => session.send(stream, past, 20)).kind).toBe("invalid_value");
  });

  it("counts the ITEMs of a server CALL's request half toward the client as callee", () => {
    const session = established({ caps, limits: SMALL }, grant(caps));
    const opening = { ...CALL, shape: 2n } as Frame;
    expect(kinds(receive(session, [opening, item(131_071)], 1))).toEqual(["frame", "frame"]);
    session.send(1, { type: "CREDIT", credit: 5n }, 20);
    drain(session);
    expect(kinds(receive(session, [item(5)], 1))).toEqual(["frame"]);
    expect(closeOf(receive(session, [item(1)], 1))?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
  });

  it("counts no credit for an empty ITEM", () => {
    const { session } = streaming();
    expect(kinds(receive(session, [item(131_071), item(0)]))).toEqual(["frame", "frame"]);
    expect(session.ended).toBe(false);
  });

  it("drops an ITEM after the client's CANCEL whatever its size, as the stream table does", () => {
    const { session, stream } = streaming();
    session.send(stream, CANCEL, 20);
    drain(session);
    expect(receive(session, [item(131_071), item(131_071)])).toEqual([]);
    expect(session.ended).toBe(false);
  });
});

describe("send window (spec 6.4)", () => {
  const caps = ["server-calls", "streams"];
  const CLIENT_STREAM = { ...CALL, shape: 2n } as Frame;
  const TIGHT = { window: 65_536n, maxFrame: 65_536n };

  function item(bytes: number): Frame {
    return { type: "ITEM", data: new Uint8Array(bytes) };
  }

  function serverLimits(limits: Partial<Welcome["limits"]>): Partial<Welcome> {
    return { ...grant(caps), limits: { ...welcome().limits, ...limits } };
  }

  function sending(limits: Partial<Welcome["limits"]> = TIGHT, opening: Frame = CLIENT_STREAM) {
    const session = established({ caps }, serverLimits(limits));
    return { session, stream: opened(session, opening) };
  }

  function receive(session: ClientSession, frames: readonly Frame[], stream: number): SessionOutput[] {
    for (const frame of frames) session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
    return drain(session);
  }

  it("refuses an ITEM past the window with no_credit, queuing nothing, and keeps what is left", () => {
    const { session, stream } = sending();
    session.send(stream, item(30_000), 20);
    session.send(stream, item(30_000), 20);
    expect(encodeError(() => session.send(stream, item(30_000), 20)).kind).toBe("no_credit");
    expect(sent(drain(session)).map((f) => (f.type === "ITEM" ? f.data.length : f.type))).toEqual([30_000, 30_000]);
    session.send(stream, item(5_536), 20);
    expect(encodeError(() => session.send(stream, item(1), 20)).kind).toBe("no_credit");
    expect(session.ended).toBe(false);
  });

  it("starts at max(window, max_frame - 1) of WELCOME limits", () => {
    const wide = sending({ window: 65_536n, maxFrame: 131_072n });
    wide.session.send(wide.stream, item(131_071), 20);
    expect(encodeError(() => wide.session.send(wide.stream, item(1), 20)).kind).toBe("no_credit");

    const large = sending({ window: 2_097_152n });
    for (const bytes of [1_048_575, 1_048_575, 2]) large.session.send(large.stream, item(bytes), 20);
    expect(encodeError(() => large.session.send(large.stream, item(1), 20)).kind).toBe("no_credit");

    const defaults = sending({});
    defaults.session.send(defaults.stream, item(1_048_575), 20);
    expect(encodeError(() => defaults.session.send(defaults.stream, item(1), 20)).kind).toBe("no_credit");
  });

  it("counts an ITEM held behind a CALL that has not left", () => {
    const session = established({ caps }, serverLimits(TIGHT));
    const stream = session.open(CLIENT_STREAM, 10);
    session.send(stream, item(30_000), 20);
    session.send(stream, item(30_000), 20);
    expect(encodeError(() => session.send(stream, item(30_000), 20)).kind).toBe("no_credit");
    expect(typesOnStreams(drain(session))).toEqual([
      [2, "CALL"],
      [2, "ITEM"],
      [2, "ITEM"],
    ]);
  });

  it("checks max_frame first and lets an empty ITEM through at a window of 0", () => {
    const { session, stream } = sending();
    session.send(stream, item(30_000), 20);
    session.send(stream, item(30_000), 20);
    session.send(stream, item(5_536), 20);
    expect(encodeError(() => session.send(stream, item(65_536), 20)).kind).toBe("frame_too_large");
    session.send(stream, item(0), 20);
    expect(sent(drain(session)).at(-1)).toEqual(item(0));
  });

  it("counts the client's ITEMs as the callee of a server stream call", () => {
    const session = established({ caps }, serverLimits(TIGHT));
    receive(session, [{ ...CALL, shape: 1n } as Frame], 1);
    session.send(1, item(65_535), 20);
    session.send(1, item(1), 20);
    expect(encodeError(() => session.send(1, item(1), 20)).kind).toBe("no_credit");
  });

  it("keeps the two directions of a bidirectional call apart, as caller and as callee", () => {
    const caller = sending(TIGHT, BIDI);
    caller.session.send(caller.stream, item(65_535), 20);
    drain(caller.session);
    expect(kinds(receive(caller.session, [item(200_000)], 2))).toEqual(["frame"]);
    caller.session.send(caller.stream, item(1), 20);
    expect(encodeError(() => caller.session.send(caller.stream, item(1), 20)).kind).toBe("no_credit");

    const callee = established({ caps }, serverLimits(TIGHT));
    receive(callee, [{ ...CALL, shape: 3n } as Frame, item(200_000)], 1);
    callee.send(1, item(65_535), 20);
    drain(callee);
    expect(kinds(receive(callee, [item(10_000)], 1))).toEqual(["frame"]);
    callee.send(1, item(1), 20);
    expect(encodeError(() => callee.send(1, item(1), 20)).kind).toBe("no_credit");
    expect(callee.ended).toBe(false);
  });

  describe("the server's CREDIT", () => {
    const credit = (n: bigint): Frame => ({ type: "CREDIT", credit: n });
    const END: Frame = { type: "END" };

    function frames(outputs: readonly SessionOutput[]): Frame[] {
      return outputs.flatMap((o) => (o.kind === "frame" ? [o.frame] : []));
    }

    function spent() {
      const { session, stream } = sending();
      session.send(stream, item(30_000), 20);
      session.send(stream, item(30_000), 20);
      drain(session);
      return { session, stream };
    }

    it("raises the window and is handed on unchanged", () => {
      const { session, stream } = spent();
      expect(frames(receive(session, [credit(24_464n)], 2))).toEqual([credit(24_464n)]);
      session.send(stream, item(30_000), 20);
      expect(encodeError(() => session.send(stream, item(1), 20)).kind).toBe("no_credit");
      expect(sent(drain(session)).map((f) => f.type)).toEqual(["ITEM"]);
    });

    it("queues nothing for an ITEM past the window, then sends ITEM and END in order once CREDIT comes", () => {
      const { session, stream } = spent();
      expect(encodeError(() => session.send(stream, item(8_000), 20)).kind).toBe("no_credit");
      expect(drain(session)).toEqual([]);
      receive(session, [credit(8_000n)], 2);
      session.send(stream, item(8_000), 20);
      session.send(stream, END, 20);
      expect(typesOnStreams(drain(session))).toEqual([
        [2, "ITEM"],
        [2, "END"],
      ]);
    });

    it("takes a CREDIT up to 2^31 - 1 and closes on one byte more, without handing it on", () => {
      const { session } = sending();
      const up = credit(MAX_WINDOW - 65_536n);
      expect(frames(receive(session, [up], 2))).toEqual([up]);
      const out = receive(session, [credit(1n)], 2);
      expect(frames(out)).toEqual([]);
      expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    });

    it("closes at once on a CREDIT of 2^62 - 1 on a call that sends ITEMs", () => {
      const { session } = sending();
      const out = receive(session, [credit(2n ** 62n - 1n)], 2);
      expect(frames(out)).toEqual([]);
      expect(closeOf(out)?.code).toBe(4000 + CloseCode.PROTOCOL_ERROR);
    });

    it("ignores a CREDIT where the client sends no more ITEMs, and hands it on", () => {
      const huge = credit(2n ** 62n - 1n);
      const none: [string, Frame, Frame[]][] = [
        ["a unary call", CALL, []],
        ["a server-stream call", { ...CALL, shape: 1n } as Frame, []],
        ["a client-stream call after END", CLIENT_STREAM, [END]],
        ["a bidirectional call after END", BIDI, [END]],
      ];
      for (const [name, opening, ending] of none) {
        const { session, stream } = sending(TIGHT, opening);
        for (const frame of ending) session.send(stream, frame, 20);
        drain(session);
        expect(frames(receive(session, [huge], 2)), name).toEqual([huge]);
        expect(session.ended, name).toBe(false);
        expect(encodeError(() => session.send(stream, item(1), 20)).kind, name).toBe("invalid_value");
      }
      const served: [string, Frame, Frame[], "refused" | "dropped"][] = [
        ["a unary server call", CALL, [], "refused"],
        ["a client-stream server call", CLIENT_STREAM, [], "refused"],
        ["a server-stream server call after CANCEL", { ...CALL, shape: 1n } as Frame, [{ type: "CANCEL" }], "dropped"],
        ["a bidirectional server call after CANCEL", BIDI, [{ type: "CANCEL" }], "dropped"],
      ];
      for (const [name, opening, after, itemAfter] of served) {
        const session = established({ caps }, serverLimits(TIGHT));
        receive(session, [opening, ...after], 1);
        expect(frames(receive(session, [huge], 1)), name).toEqual([huge]);
        expect(session.ended, name).toBe(false);
        if (itemAfter === "refused") {
          expect(encodeError(() => session.send(1, item(1), 20)).kind, name).toBe("invalid_value");
        } else {
          session.send(1, item(1), 20);
          expect(sent(drain(session)), name).toEqual([]);
        }
      }
    });

    it("raises the caller's window on a bidirectional call after the server's END", () => {
      const { session, stream } = sending(TIGHT, BIDI);
      drain(session);
      receive(session, [END], 2);
      expect(session.sendWindow(stream)).toBe(65_536);
      expect(frames(receive(session, [credit(10n)], 2))).toEqual([credit(10n)]);
      expect(session.sendWindow(stream)).toBe(65_546);
      session.send(stream, item(65_535), 20);
      session.send(stream, item(11), 20);
      expect(sent(drain(session)).map((f) => f.type)).toEqual(["ITEM", "ITEM"]);
      expect(session.ended).toBe(false);
    });

    it("counts every CREDIT of a flood, handing each on", () => {
      const { session, stream } = sending();
      session.send(stream, item(32_768), 20);
      session.send(stream, item(32_768), 20);
      drain(session);
      expect(encodeError(() => session.send(stream, item(1), 20)).kind).toBe("no_credit");
      const flood = Array.from({ length: 50_000 }, () => ({ stream: 2, frame: credit(1n) }));
      session.handleInput({ kind: "message", data: messageOf(flood) }, 20);
      expect(frames(drain(session))).toHaveLength(50_000);
      session.send(stream, item(50_000), 20);
      expect(encodeError(() => session.send(stream, item(1), 20)).kind).toBe("no_credit");
    });

    it("raises the callee's window on a server call and ignores it once the response half ended", () => {
      const session = established({ caps }, serverLimits(TIGHT));
      receive(session, [{ ...CALL, shape: 1n } as Frame], 1);
      session.send(1, item(65_535), 20);
      session.send(1, item(1), 20);
      drain(session);
      expect(frames(receive(session, [credit(10n)], 1))).toEqual([credit(10n)]);
      session.send(1, item(10), 20);
      expect(encodeError(() => session.send(1, item(1), 20)).kind).toBe("no_credit");
      session.send(1, END, 20);
      expect(frames(receive(session, [credit(2n ** 62n - 1n)], 1))).toEqual([]);
      expect(session.ended).toBe(false);
    });
  });

  describe("sendWindow", () => {
    it("reads what is left for a handle, through spending and a CREDIT", () => {
      const { session, stream } = sending();
      expect(session.sendWindow(stream)).toBe(65_536);
      session.send(stream, item(30_000), 20);
      session.send(stream, item(30_000), 20);
      expect(session.sendWindow(stream)).toBe(5_536);
      receive(session, [{ type: "CREDIT", credit: 24_464n }], 2);
      expect(session.sendWindow(stream)).toBe(30_000);
      session.send(stream, item(30_000), 20);
      expect(session.sendWindow(stream)).toBe(0);
    });

    it("answers for a handle whose CALL is still queued", () => {
      const session = established({ caps }, serverLimits(TIGHT));
      const stream = session.open(CLIENT_STREAM, 10);
      session.send(stream, item(100), 20);
      expect(session.sendWindow(stream)).toBe(65_436);
    });

    it("reads a server call by its odd number as the callee", () => {
      const session = established({ caps }, serverLimits(TIGHT));
      receive(session, [{ ...CALL, shape: 3n } as Frame], 1);
      session.send(1, item(10), 20);
      expect(session.sendWindow(1)).toBe(65_526);
    });

    it("is undefined where the client sends no ITEMs", () => {
      const unary = sending(TIGHT, CALL);
      expect(unary.session.sendWindow(unary.stream)).toBeUndefined();
      const serverStream = sending(TIGHT, { ...CALL, shape: 1n } as Frame);
      expect(serverStream.session.sendWindow(serverStream.stream)).toBeUndefined();
      const ended = sending();
      ended.session.send(ended.stream, { type: "END" }, 20);
      expect(ended.session.sendWindow(ended.stream)).toBeUndefined();
      for (const shape of [0n, 2n]) {
        const served = established({ caps }, serverLimits(TIGHT));
        receive(served, [{ ...CALL, shape } as Frame], 1);
        expect(served.sendWindow(1), `shape ${shape}`).toBeUndefined();
      }
      for (const shape of [1n, 3n]) {
        const cancelled = established({ caps }, serverLimits(TIGHT));
        receive(cancelled, [{ ...CALL, shape } as Frame, { type: "CANCEL" }], 1);
        expect(cancelled.sendWindow(1), `shape ${shape} after CANCEL`).toBeUndefined();
      }
    });

    it("is undefined for a withdrawn handle and another session's handle", () => {
      const session = established({ caps }, serverLimits(TIGHT));
      const withdrawn = session.open(CLIENT_STREAM, 10);
      expect(session.withdraw(withdrawn)).toBe(true);
      expect(session.sendWindow(withdrawn)).toBeUndefined();
      const other = sending();
      expect(session.sendWindow(other.stream)).toBeUndefined();
    });

    it("is undefined for an even number, an unknown odd one, NaN and a negative", () => {
      const { session } = sending();
      for (const stream of [0, 2, 4, 3, 1.5, -1, -3, Number.NaN, Number.MAX_SAFE_INTEGER]) {
        expect(session.sendWindow(stream), `${stream}`).toBeUndefined();
      }
    });

    it("is undefined before the session is established and after it ended", () => {
      const fresh = new ClientSession({}, 0);
      expect(fresh.sendWindow(1)).toBeUndefined();
      const { session, stream } = sending();
      session.close(CloseCode.NORMAL, undefined, 30);
      expect(session.sendWindow(stream)).toBeUndefined();
    });
  });
});

describe("order within a stream (spec 8.9)", () => {
  const caps = ["server-calls", "streams"];
  const CLIENT_STREAM = { ...CALL, shape: 2n } as Frame;
  const SERVER_STREAM = { ...CALL, shape: 1n } as Frame;
  const END: Frame = { type: "END" };
  const item = (bytes = 1): Frame => ({ type: "ITEM", data: new Uint8Array(bytes) });

  function streaming(): ClientSession {
    return established({ caps }, grant(caps));
  }

  function servingStreams(): ClientSession {
    const session = streaming();
    session.handleInput({ kind: "message", data: message(SERVER_STREAM, 1) }, 10);
    drain(session);
    return session;
  }

  function types(session: ClientSession): [number, Frame["type"]][] {
    return typesOnStreams(drain(session));
  }

  function receive(session: ClientSession, frame: Frame, stream: number): SessionOutput[] {
    session.handleInput({ kind: "message", data: message(frame, stream) }, 20);
    return drain(session);
  }

  it("sends ITEM, then END, on an opened stream in that order", () => {
    const session = streaming();
    const stream = opened(session, CLIENT_STREAM);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    expect(types(session)).toEqual([
      [2, "ITEM"],
      [2, "END"],
    ]);
  });

  it("sends ITEM, then END, held on a stream whose CALL has not left, in that order", () => {
    const session = streaming();
    const stream = session.open(CLIENT_STREAM, 20);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    expect(types(session)).toEqual([
      [2, "CALL"],
      [2, "ITEM"],
      [2, "END"],
    ]);
  });

  it("keeps other streams' frames apart from a waiting ITEM's order", () => {
    const session = streaming();
    const first = opened(session, CLIENT_STREAM);
    const second = opened(session, CLIENT_STREAM);
    session.send(first, item(), 20);
    session.send(second, END, 20);
    session.send(first, END, 20);
    expect(types(session)).toEqual([
      [4, "END"],
      [2, "ITEM"],
      [2, "END"],
    ]);
  });

  it("sends a callee's ITEM, then END, in that order", () => {
    const session = servingStreams();
    session.send(1, item(), 20);
    session.send(1, END, 20);
    expect(types(session)).toEqual([
      [1, "ITEM"],
      [1, "END"],
    ]);
  });

  it("sends a callee's ITEM, then ERROR, in that order", () => {
    const session = servingStreams();
    session.send(1, item(), 20);
    session.send(1, ERROR, 20);
    expect(types(session)).toEqual([
      [1, "ITEM"],
      [1, "ERROR"],
    ]);
  });

  it("lets a CREDIT queued after a bidi stream's waiting ITEM leave before it", () => {
    const session = streaming();
    const stream = opened(session, BIDI);
    session.send(stream, item(), 20);
    session.send(stream, { type: "CREDIT", credit: 10n }, 20);
    expect(types(session)).toEqual([
      [2, "CREDIT"],
      [2, "ITEM"],
    ]);
  });

  it("sends a CANCEL alone when the stream's ITEM and END have not left", () => {
    const session = streaming();
    const stream = opened(session, CLIENT_STREAM);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    session.send(stream, CANCEL, 20);
    expect(types(session)).toEqual([[2, "CANCEL"]]);
  });

  it("sends a CANCEL alone when the ITEM and END were held behind a CALL", () => {
    const session = streaming();
    const stream = session.open(CLIENT_STREAM, 20);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    session.send(stream, CANCEL, 20);
    expect(types(session)).toEqual([
      [2, "CALL"],
      [2, "CANCEL"],
    ]);
  });

  it("drops only the cancelled stream's frames", () => {
    const session = streaming();
    const first = opened(session, CLIENT_STREAM);
    const second = opened(session, CLIENT_STREAM);
    session.send(first, item(), 20);
    session.send(second, item(), 20);
    session.send(first, CANCEL, 20);
    expect(types(session)).toEqual([
      [2, "CANCEL"],
      [4, "ITEM"],
    ]);
  });

  it("drops the unsent ITEM and END when the callee's RESULT completes a client stream", () => {
    const session = streaming();
    const stream = opened(session, CLIENT_STREAM);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    expect(kinds(receive(session, RESULT, 2))).toEqual(["frame"]);
  });

  it("drops the unsent ITEM when the callee's ERROR ends a bidi stream", () => {
    const session = streaming();
    const stream = opened(session, BIDI);
    session.send(stream, item(), 20);
    expect(kinds(receive(session, ERROR, 2))).toEqual(["frame"]);
  });

  it("keeps the unsent ITEM when the callee's END closes only a bidi stream's response half", () => {
    const session = streaming();
    const stream = opened(session, BIDI);
    session.send(stream, item(), 20);
    expect(kinds(receive(session, END, 2))).toEqual(["transmit ITEM", "frame"]);
  });

  it("leaves nothing behind once the session ends", () => {
    const session = streaming();
    const stream = opened(session, CLIENT_STREAM);
    session.send(stream, item(), 20);
    session.send(stream, END, 20);
    session.close(CloseCode.NORMAL, undefined, 30);
    expect(kinds(drain(session))).toEqual(["transmit CLOSE", "close_transport", "ended"]);
    expect(session.pollOutput()).toBeUndefined();
  });
});

describe("what the driver holds back (spec 4.3)", () => {
  const caps = ["server-calls", "streams"];
  const CLIENT_STREAM = { ...CALL, shape: 2n } as Frame;
  const END: Frame = { type: "END" };
  const item: Frame = { type: "ITEM", data: new Uint8Array(1) };

  function streaming(): ClientSession {
    return established({ caps }, grant(caps));
  }

  function drainHeld(session: ClientSession): SessionOutput[] {
    const out: SessionOutput[] = [];
    const held = { backpressure: true };
    for (let o = session.pollOutput(held); o !== undefined; o = session.pollOutput(held)) out.push(o);
    return out;
  }

  it("names the stream of an ITEM in `carries`, and no other output", () => {
    const session = streaming();
    const stream = session.open(CLIENT_STREAM, 20);
    session.send(stream, item, 20);
    session.send(stream, END, 20);
    session.send(0, NOTIFY, 20);
    session.send(0, { type: "PING", data: NOTHING }, 20);
    const carried = drain(session).flatMap((o) => (o.kind === "transmit" ? [[sent([o])[0]?.type, o.carries]] : []));
    expect(carried).toEqual([
      ["PING", undefined],
      ["NOTIFY", undefined],
      ["CALL", undefined],
      ["ITEM", 2],
      ["END", undefined],
    ]);
  });

  describe("pollOutput with backpressure", () => {
    function queued() {
      const session = streaming();
      const bidi = opened(session, BIDI);
      const ending = opened(session, CLIENT_STREAM);
      const waiting = opened(session, CLIENT_STREAM);
      const unary = opened(session);
      session.send(bidi, item, 20);
      session.send(bidi, { type: "CREDIT", credit: 10n }, 20);
      session.send(unary, CANCEL, 20);
      session.send(ending, END, 20);
      session.send(waiting, item, 20);
      session.send(waiting, END, 20);
      session.send(0, NOTIFY, 20);
      session.open(CALL, 20);
      session.handleInput({ kind: "timeout" }, 20 + HB);
      return session;
    }

    it("returns the first and second classes and the received frames, and leaves the rest queued", () => {
      const session = queued();
      session.handleInput({ kind: "message", data: message({ type: "CREDIT", credit: 5n }, 2) }, 20 + HB);
      expect(kinds(drainHeld(session))).toEqual([
        "transmit PING",
        "transmit CREDIT",
        "transmit CANCEL",
        "transmit END",
        "frame",
      ]);
      expect(session.queuedBulk).toBe(true);
      expect(typesOnStreams(drain(session))).toEqual([
        [0, "NOTIFY"],
        [2, "ITEM"],
        [6, "ITEM"],
        [6, "END"],
        [10, "CALL"],
      ]);
      expect(session.queuedBulk).toBe(false);
    });

    it("keeps an END behind its stream's waiting ITEM", () => {
      const session = streaming();
      const stream = opened(session, CLIENT_STREAM);
      session.send(stream, item, 20);
      session.send(stream, END, 20);
      expect(drainHeld(session)).toEqual([]);
      expect(session.queuedBulk).toBe(true);
    });

    it("reports no bulk while only dropped frames wait in the third to fifth classes", () => {
      const session = streaming();
      const cancelled = opened(session, CLIENT_STREAM);
      const answered = opened(session, CLIENT_STREAM);
      session.send(cancelled, item, 20);
      session.send(cancelled, END, 20);
      session.send(cancelled, CANCEL, 20);
      session.send(answered, item, 20);
      session.handleInput({ kind: "message", data: message(RESULT, 4) }, 20);
      const withdrawn = session.open(CALL, 20);
      expect(session.withdraw(withdrawn)).toBe(true);
      expect(kinds(drainHeld(session))).toEqual(["transmit CANCEL", "frame"]);
      expect(session.queuedBulk).toBe(false);
    });

    describe("discard on a server call stream", () => {
      const SERVER_STREAM = { ...CALL, shape: 1n } as Frame;

      function serving(): ClientSession {
        const session = streaming();
        session.handleInput({ kind: "message", data: message(SERVER_STREAM, 1) }, 10);
        drain(session);
        return session;
      }

      it("drops the waiting ITEM, so the ERROR after it leaves alone", () => {
        const session = serving();
        session.send(1, item, 20);
        expect(session.queuedBulk).toBe(true);
        session.discard(1);
        expect(session.queuedBulk).toBe(false);
        session.send(1, ERROR, 20);
        expect(typesOnStreams(drain(session))).toEqual([[1, "ERROR"]]);
      });

      it("lets the ERROR leave under backpressure while the ITEM is still queued", () => {
        const session = serving();
        session.send(1, item, 20);
        session.discard(1);
        session.send(1, ERROR, 20);
        expect(typesOnStreams(drainHeld(session))).toEqual([[1, "ERROR"]]);
        expect(session.queuedBulk).toBe(false);
        expect(drain(session)).toEqual([]);
      });

      it("sends frames queued after a discard in order, and counts them as bulk", () => {
        const session = serving();
        session.send(1, item, 20);
        session.discard(1);
        session.send(1, item, 20);
        expect(session.queuedBulk).toBe(true);
        session.send(1, END, 20);
        expect(typesOnStreams(drain(session))).toEqual([
          [1, "ITEM"],
          [1, "END"],
        ]);
        expect(session.queuedBulk).toBe(false);
      });

      it("forgets only a server call: the client's own call stays open", () => {
        const session = serving();
        const own = opened(session);
        const id = own.id as number;
        const before = session.openCalls;
        session.forget(id);
        session.forget(1);
        session.forget(99);
        session.forget(1);
        expect(session.openCalls).toBe(before - 1);
        session.handleInput({ kind: "message", data: concat([message(RESULT, id), message(item, 1)]) }, 30);
        const frames = drain(session).flatMap((output) =>
          output.kind === "frame" ? [[output.stream, output.frame.type]] : [],
        );
        expect([frames, session.ended]).toEqual([[[id, "RESULT"]], false]);
      });

      it("forgets nothing once the session has ended: it keeps the count it ended with", () => {
        const session = serving();
        session.handleInput({ kind: "transport_closed", code: 1006 }, 20);
        drain(session);
        const before = session.openCalls;
        session.forget(1);
        expect([session.ended, before, session.openCalls]).toEqual([true, 1, 1]);
      });
    });

    it("reports no bulk while only the first and second classes wait", () => {
      const session = streaming();
      const stream = opened(session, CLIENT_STREAM);
      expect(session.queuedBulk).toBe(false);
      session.send(stream, END, 20);
      expect(session.queuedBulk).toBe(false);
      expect(typesOnStreams(drainHeld(session))).toEqual([[2, "END"]]);
    });
  });
});
