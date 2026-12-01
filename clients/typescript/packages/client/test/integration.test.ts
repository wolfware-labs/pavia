import { describe, expect, it } from "vitest";
import {
  type CallSignature,
  CloseCode,
  type Connection,
  connect,
  type Ending,
  Handlers,
  type NotifySignature,
} from "../src/index.js";

const URL = process.env["PAVIA_TS_PEER_URL"];
const HOLD_INTERVALS = 5;
const ASK: CallSignature = { method: "peer/ask", params: ["string"], returns: "bool", types: {} };
const CONFIRM: CallSignature = { method: "peer/confirm", params: ["string"], returns: "bool", types: {} };
const TOLD: NotifySignature = { method: "peer/told", params: ["string"], types: {} };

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
});
