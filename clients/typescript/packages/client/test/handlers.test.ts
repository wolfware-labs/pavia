import { describe, expect, it } from "vitest";
import {
  type BidiStreamSignature,
  type CallSignature,
  type ClientStreamSignature,
  Handlers,
  type NotifySignature,
  type ServerStreamSignature,
} from "../src/generated/index.js";
import { findMethod, isStreamingMethod } from "../src/handlers.js";

const CONFIRM: CallSignature = { method: "chat/confirm", params: ["string"], returns: "bool", types: {} };
const FEED: ServerStreamSignature = { method: "chat/feed", params: ["string"], yields: "u32", types: {} };
const UPLOAD: ClientStreamSignature = { method: "chat/upload", params: [], accepts: "u32", returns: "u32", types: {} };
const TALK: BidiStreamSignature = { method: "chat/talk", params: [], accepts: "u32", yields: "u32", types: {} };
const NOTICE: NotifySignature = { method: "chat/system_notice", params: ["string"], types: {} };

describe("Handlers", () => {
  it("keys a call and a notification by their signature's method", () => {
    const confirm = () => true;
    const notice = () => {};
    const handlers = new Handlers().call(CONFIRM, confirm).notify(NOTICE, notice);
    const methods = handlers.methods();
    expect(handlers.size).toBe(2);
    expect(findMethod(methods, "chat/confirm")).toEqual({ kind: "call", signature: CONFIRM, run: confirm });
    expect(findMethod(methods, "chat/system_notice")).toEqual({ kind: "notify", signature: NOTICE, run: notice });
  });

  it("registers a server-stream handler by its own kind, and says which kinds stream", () => {
    const feed = () => [1];
    const handlers = new Handlers().call(CONFIRM, () => true).notify(NOTICE, () => {}).serverStream(FEED, feed);
    const methods = handlers.methods();
    expect(findMethod(methods, "chat/feed")).toEqual({ kind: "serverStream", signature: FEED, run: feed });
    const streaming = [...methods.values()].map((method) => [method.kind, isStreamingMethod(method)]);
    expect(streaming).toEqual([
      ["call", false],
      ["notify", false],
      ["serverStream", true],
    ]);
  });

  it("registers a client-stream handler by its own kind", () => {
    const upload = () => 1;
    const methods = new Handlers().clientStream(UPLOAD, upload).methods();
    expect(findMethod(methods, "chat/upload")).toEqual({ kind: "clientStream", signature: UPLOAD, run: upload });
    expect(isStreamingMethod(findMethod(methods, "chat/upload") as never)).toBe(true);
    expect(() => new Handlers().clientStream({ ...UPLOAD, method: "chat" }, upload)).toThrow(RangeError);
    expect(() => new Handlers().serverStream(FEED, () => []).clientStream({ ...UPLOAD, method: "chat/feed" }, upload)).toThrow(
      "already has a handler",
    );
  });

  it("registers a bidirectional handler by its own kind", () => {
    const talk = () => [1];
    const methods = new Handlers().bidiStream(TALK, talk).methods();
    expect(findMethod(methods, "chat/talk")).toEqual({ kind: "bidiStream", signature: TALK, run: talk });
    expect(() => new Handlers().bidiStream({ ...TALK, method: "chat" }, talk)).toThrow(RangeError);
    expect(() => new Handlers().bidiStream(TALK, talk).bidiStream(TALK, talk)).toThrow("already has a handler");
  });

  it("refuses a second handler for the same path, whatever its kind", () => {
    const handlers = new Handlers().call(CONFIRM, () => true);
    expect(() => handlers.call(CONFIRM, () => false)).toThrow("chat/confirm already has a handler");
    expect(() => handlers.notify({ ...NOTICE, method: "chat/confirm" }, () => {})).toThrow("already has a handler");
    expect(() => handlers.serverStream({ ...FEED, method: "chat/confirm" }, () => [])).toThrow("already has a handler");
    expect(handlers.size).toBe(1);
  });

  it("refuses a signature whose method is not a service/method path", () => {
    const long = "a".repeat(256);
    for (const method of ["chat", "chat/", "/confirm", "chat/con-firm", "a/b/c", "1chat/confirm", `chat/${long}`]) {
      expect(() => new Handlers().call({ ...CONFIRM, method }, () => true), method).toThrow(RangeError);
      expect(() => new Handlers().notify({ ...NOTICE, method }, () => {}), method).toThrow(RangeError);
      expect(() => new Handlers().serverStream({ ...FEED, method }, () => []), method).toThrow(RangeError);
    }
  });

  it("registers a path whose segments are 255 bytes long", () => {
    const method = `${"s".repeat(255)}/${"m".repeat(255)}`;
    expect(new Handlers().notify({ ...NOTICE, method }, () => {}).size).toBe(1);
  });

  it("finds nothing for a path outside the method grammar or one never registered", () => {
    const methods = new Handlers().call(CONFIRM, () => true).methods();
    for (const path of ["chat/constructor", "chat/__proto__", "chat/toString", "chat/missing", "chat\u0000/confirm"]) {
      expect(findMethod(methods, path), path).toBeUndefined();
    }
    expect(findMethod(new Map(), "constructor")).toBeUndefined();
  });

  it("gives a copy, so a later registration does not reach a running connection", () => {
    const handlers = new Handlers();
    const methods = handlers.methods();
    handlers.call(CONFIRM, () => true);
    expect(methods.size).toBe(0);
  });
});
