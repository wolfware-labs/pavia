import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { StatusCode, StatusError } from "../src/index.js";
import { type Types } from "../src/generated/index.js";
import { encodeData } from "../src/wire/index.js";
import { establishedStreaming, FakeSocket } from "./fake-socket.js";
import { type Case, cases, failure, hexToBytes } from "./support.js";
import { ChatClient, ChatSendError, CONTRACT, type Message, type SendError } from "./generated/contract.js";

const MESSAGE: Types = {
  MessageId: { alias: "uuid" },
  Message: {
    struct: {
      fields: [
        { name: "id", type: { ref: "MessageId" } },
        { name: "author", type: "string" },
        { name: "text", type: "string" },
        { name: "sent_at", type: "timestamp" },
      ],
    },
  },
};

const SEND_ERROR: Types = {
  SendError: {
    enum: {
      variants: [
        { name: "RoomNotFound" },
        { name: "TooLong", type: { struct: { fields: [{ name: "max", type: "u32" }] } } },
      ],
    },
  },
};

async function open() {
  const { connection, ws } = await establishedStreaming();
  return { connection, ws, chat: new ChatClient(connection) };
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.last = undefined;
  FakeSocket.count = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("the generated client of the example app", () => {
  it("calls chat/send with its arguments and resolves with the message ID", async () => {
    const { ws, chat } = await open();
    const pending = chat.send("lobby", "hi");
    const sent = ws.sentOn.filter(({ frame }) => frame.type === "CALL").map(({ frame }) => frame);
    expect(sent).toEqual([{
      type: "CALL",
      method: "chat/send",
      shape: 0n,
      data: encodeData({ tuple: ["string", "string"] }, {}, ["lobby", "hi"], "cbor"),
    }]);
    const id = "0b6a4c3e-1d2f-4a5b-8c7d-9e0f1a2b3c4d";
    ws.receive({ type: "RESULT", data: encodeData("uuid", {}, id, "cbor") }, 2);
    await expect(pending).resolves.toBe(id);
  });

  it("rejects chat/send with a ChatSendError whose detail is the decoded SendError", async () => {
    const { ws, chat } = await open();
    const pending = chat.send("lobby", "x".repeat(5000));
    const detail: SendError = { kind: "TooLong", value: { max: 4000 } };
    const data = encodeData({ ref: "SendError" }, SEND_ERROR, detail, "cbor");
    ws.receive({ type: "ERROR", code: 3n, msg: "too long", data }, 2);
    const error = await failure(pending);
    expect(error).toBeInstanceOf(ChatSendError);
    expect(error).toBeInstanceOf(StatusError);
    const failed = error as ChatSendError;
    expect([failed.name, failed.code, failed.message, failed.detail, failed.nx]).toEqual([
      "ChatSendError",
      StatusCode.INVALID_ARGUMENT,
      "too long",
      detail,
      false,
    ]);
  });

  it("passes a local refusal through as a ChatSendError with nx", async () => {
    const { ws, chat } = await open();
    ws.receive({ type: "CLOSE", code: 7n });
    const error = await failure(chat.send("lobby", "hi"));
    expect(error).toBeInstanceOf(ChatSendError);
    expect([(error as ChatSendError).code, (error as ChatSendError).nx]).toEqual([StatusCode.UNAVAILABLE, true]);
  });

  it("sends chat/typing as a notification", async () => {
    const { ws, chat } = await open();
    expect(chat.typing("lobby")).toBeUndefined();
    expect(ws.sentOn.filter(({ frame }) => frame.type === "NOTIFY")).toEqual([
      {
        stream: 0,
        frame: {
          type: "NOTIFY",
          method: "chat/typing",
          data: encodeData({ tuple: ["string"] }, {}, ["lobby"], "cbor"),
        },
      },
    ]);
  });

  it("streams chat/history through the generated proxy, granting each message back as it is read", async () => {
    const { ws, chat } = await open();
    const history = chat.history("lobby");
    expect(ws.sentOn.filter(({ frame }) => frame.type === "CALL")).toEqual([]);
    const sentAt = new Date("2026-12-05T10:00:00Z");
    const messages: Message[] = ["one", "two"].map((text, n) => ({
      id: `0b6a4c3e-1d2f-4a5b-8c7d-9e0f1a2b3c4${n}`,
      author: "ada",
      text,
      sent_at: sentAt,
    }));
    const items = messages.map((m) => encodeData({ ref: "Message" }, MESSAGE, m, "cbor"));
    const seen: Message[] = [];
    const reading = (async () => {
      for await (const message of history) seen.push(message);
    })();
    await vi.advanceTimersByTimeAsync(0);
    const call = ws.sentOn.find(({ frame }) => frame.type === "CALL");
    expect(call).toEqual({
      stream: 2,
      frame: {
        type: "CALL",
        method: "chat/history",
        shape: 1n,
        data: encodeData({ tuple: ["string"] }, {}, ["lobby"], "cbor"),
      },
    });
    for (const data of items) ws.receive({ type: "ITEM", data }, 2);
    await vi.advanceTimersByTimeAsync(0);
    ws.receive({ type: "END" }, 2);
    await reading;
    expect(seen).toEqual(messages);
    const credits = ws.sentOn.filter(({ frame }) => frame.type === "CREDIT").map(({ frame }) => frame);
    expect(credits).toEqual(items.map((data) => ({ type: "CREDIT", credit: BigInt(data.length) })));
  });

  it("sends chat/upload's items and END through the generated proxy and resolves with the RESULT", async () => {
    const { ws, chat } = await open();
    const parts = [new Uint8Array([1, 2]), new Uint8Array([3])];
    async function* feed(): AsyncIterable<Uint8Array> {
      yield* parts;
    }
    const uploaded = chat.upload(feed());
    await vi.advanceTimersByTimeAsync(0);
    const sent = ws.sentOn.filter(({ stream }) => stream === 2).map(({ frame }) => frame);
    expect(sent).toEqual([
      { type: "CALL", method: "chat/upload", shape: 2n, data: encodeData({ tuple: [] }, {}, [], "cbor") },
      ...parts.map((part) => ({ type: "ITEM", data: encodeData("bytes", {}, part, "cbor") })),
      { type: "END" },
    ]);
    ws.receive({ type: "RESULT", data: encodeData("u64", {}, 3n, "cbor") }, 2);
    await expect(uploaded).resolves.toBe(3n);
  });

  it("holds the fingerprint of the example manifest's vector", () => {
    const vector = cases("fingerprints").find(({ c }) => c["id"] === "example-app");
    expect(vector, "fingerprints vector example-app").toBeDefined();
    const { c } = vector as Case;
    const manifest = new URL("../../../../../crates/pavia-server/tests/manifest/example.json", import.meta.url);
    expect(c["manifest"]).toEqual(JSON.parse(readFileSync(manifest, "utf8")));
    expect(CONTRACT).toEqual(hexToBytes(c["fingerprint"] as string));
  });
});
