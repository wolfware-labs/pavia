import { describe, expect, it } from "vitest";
import { CloseCode, type Connection, connect, type Ending } from "../src/index.js";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  Handlers,
  type NotifySignature,
  type ServerStreamSignature,
} from "../src/generated/index.js";

const URL = process.env["PAVIA_TS_PEER_URL"];
const HOLD_INTERVALS = 5;
const ASK: CallSignature = { method: "peer/ask", params: ["string"], returns: "bool", types: {} };
const CONFIRM: CallSignature = { method: "peer/confirm", params: ["string"], returns: "bool", types: {} };
const TOLD: NotifySignature = { method: "peer/told", params: ["string"], types: {} };
const COUNT: ServerStreamSignature = { method: "peer/count", params: ["u64"], yields: "u64", types: {} };
const UPLOAD: ClientStreamSignature = {
  method: "peer/upload",
  params: [],
  accepts: "bytes",
  returns: "u64",
  types: {},
};

const ECHO: BidiStreamSignature = {
  method: "peer/echo",
  params: [],
  accepts: "bytes",
  yields: "bytes",
  types: {},
};

function after(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

describe.skipIf(URL === undefined)("against the Rust server (crates/pavia-server/examples/ts-peer.rs)", () => {
  it("completes the handshake and holds the session through several hb intervals", async () => {
    const connection: Connection = await connect(URL as string, { codecs: ["cbor"] });
    const hb = Number(connection.welcome.hb);
    const idle = Number(connection.welcome.idle);
    expect([connection.welcome.version, connection.welcome.codec, hb < idle]).toEqual([1n, "cbor", true]);
    let ended: Ending | undefined;
    connection.addEventListener("close", (event) => {
      ended = (event as CustomEvent<Ending>).detail;
    });
    const hold = Math.max(HOLD_INTERVALS * hb, idle * 2);
    await after(hold);
    expect(ended).toBeUndefined();
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);

  it("answers the server's call and takes its notification while a call of the client runs", async () => {
    let toldWith: (text: unknown) => void = () => {};
    const told = new Promise<unknown>((resolve) => {
      toldWith = resolve;
    });
    const asked: unknown[] = [];
    const handlers = new Handlers()
      .call(CONFIRM, (args) => (asked.push(args[0]), args[0] === "proceed?"))
      .notify(TOLD, (args) => toldWith(args[0]));
    const connection = await connect(URL as string, { codecs: ["cbor"], handlers });
    await expect(connection.call<boolean>(ASK, ["proceed?"])).resolves.toBe(true);
    await expect(told).resolves.toBe("proceed?");
    expect(asked).toEqual(["proceed?"]);
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);

  it("streams peer/count to the end, then leaves a second stream half way with break", async () => {
    const connection = await connect(URL as string, { codecs: ["cbor"], caps: ["streams"] });
    const all: bigint[] = [];
    for await (const n of connection.serverStream<bigint>(COUNT, [5n])) all.push(n);
    expect(all).toEqual([1n, 2n, 3n, 4n, 5n]);
    const half: bigint[] = [];
    for await (const n of connection.serverStream<bigint>(COUNT, [1000n])) {
      half.push(n);
      if (n === 500n) break;
    }
    expect([half.length, half.at(-1)]).toEqual([500, 500n]);
    const again: bigint[] = [];
    for await (const n of connection.serverStream<bigint>(COUNT, [2n])) again.push(n);
    expect(again).toEqual([1n, 2n]);
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);

  it("streams past the 64 KiB starting credit on CREDIT grants, then streams again", async () => {
    const limits = { window: 65_536n, maxFrame: 65_536n };
    const connection = await connect(URL as string, { codecs: ["cbor"], caps: ["streams"], limits });
    let count = 0;
    let last: bigint | undefined;
    for await (const n of connection.serverStream<bigint>(COUNT, [25_000n])) {
      count += 1;
      last = n;
    }
    expect([count, last]).toEqual([25_000, 25_000n]);
    const again: bigint[] = [];
    for await (const n of connection.serverStream<bigint>(COUNT, [2n])) again.push(n);
    expect(again).toEqual([1n, 2n]);
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);

  it("uploads past the server's starting credit on CREDIT grants, then uploads again", async () => {
    const connection = await connect(URL as string, { codecs: ["cbor"], caps: ["streams"] });
    function* chunks(count: number): Generator<Uint8Array> {
      for (let index = 0; index < count; index += 1) yield new Uint8Array(8_192).fill(index % 256);
    }
    expect(await connection.clientStream(UPLOAD, [], chunks(300))).toBe(300n);
    expect(await connection.clientStream(UPLOAD, [], chunks(3))).toBe(3n);
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);

  it("echoes past both starting credits, then echoes again", async () => {
    const connection = await connect(URL as string, { codecs: ["cbor"], caps: ["streams"] });
    const chunk = (index: number) => new Uint8Array(8_192).fill(index % 256);
    function* chunks(count: number): Generator<Uint8Array> {
      for (let index = 0; index < count; index += 1) yield chunk(index);
    }
    for (const count of [300, 3]) {
      let index = 0;
      for await (const echoed of connection.bidiStream<Uint8Array>(ECHO, [], chunks(count))) {
        expect(echoed).toEqual(chunk(index));
        index += 1;
      }
      expect(index).toBe(count);
    }
    const ending = await connection.close(CloseCode.NORMAL, "done");
    expect(ending).toMatchObject({ kind: "closed", by: "local", code: CloseCode.NORMAL });
  }, 20_000);
});
