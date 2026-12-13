import process from "node:process";
import { setTimeout as sleep } from "node:timers/promises";
import { expect, test } from "@playwright/test";
import { type CallContext, type Connection, connect, StatusCode } from "@pavia/client";
import { registerVisitorsHandlers, VisitorsClient } from "../src/contract.js";

const JOIN_SPACING_MS = 1_000;
const PAST_SPACING_MS = JOIN_SPACING_MS + 100;

const TOO_SOON = { code: StatusCode.RESOURCE_EXHAUSTED, message: "this session joined less than 1 second ago" };
const STILL_RUNNING = {
  code: StatusCode.RESOURCE_EXHAUSTED,
  message: "the previous visitors/join of this session is still running",
};

interface Visitor {
  readonly client: VisitorsClient;
  readonly connection: Connection;
}

type Confirm = (question: string, context: CallContext) => boolean | Promise<boolean>;

test.describe("the join gate of a session, reached through the real handler", () => {
  const open: Connection[] = [];

  test.afterEach(async () => {
    await Promise.all(open.splice(0).map((connection) => connection.close()));
  });

  async function visit(confirm: Confirm = () => false): Promise<Visitor> {
    const page = process.env["PAVIA_DEMO_PAGE_URL"];
    if (page === undefined || page === "") {
      throw new Error("PAVIA_DEMO_PAGE_URL is not set: the web server of playwright.config.mjs prints it");
    }
    const url = new URL("/rt", page);
    url.protocol = "ws:";
    const handlers = registerVisitorsHandlers({ confirm, joined: () => undefined, ping: () => undefined });
    const connection = await connect(url, { handlers });
    open.push(connection);
    return { client: new VisitorsClient(connection), connection };
  }

  test("refuses a second join at once", async () => {
    const { client } = await visit();
    expect(await client.join("Ana")).toBe(0n);
    await expect(client.join("Ana")).rejects.toMatchObject(TOO_SOON);
  });

  test("refuses a join while the first waits on its confirm", async () => {
    const { client: first } = await visit();
    await first.join("Ana");
    let ask!: () => void;
    const asked = new Promise<void>((resolve) => {
      ask = resolve;
    });
    let answer!: (given: boolean) => void;
    const answered = new Promise<boolean>((resolve) => {
      answer = resolve;
    });
    const { client } = await visit(() => {
      ask();
      return answered;
    });
    const joining = client.join("Ben");
    await asked;
    await expect(client.join("Ben")).rejects.toMatchObject(STILL_RUNNING);
    answer(false);
    expect(await joining).toBe(0n);
  });

  test("admits a join more than a second after the last one", async () => {
    const { client } = await visit();
    await client.join("Ana");
    await sleep(PAST_SPACING_MS);
    expect(await client.join("Ana")).toBe(0n);
  });

  test("frees the gate when a join is aborted", async () => {
    const { client: first, connection: firstConnection } = await visit();
    await first.join("Ana");
    let ask!: () => void;
    const asked = new Promise<void>((resolve) => {
      ask = resolve;
    });
    let questions = 0;
    const { client } = await visit((_question, { signal }) => {
      if (++questions > 1) return false;
      ask();
      return new Promise<boolean>((resolve) => {
        signal.addEventListener("abort", () => resolve(false), { once: true });
      });
    });
    const controller = new AbortController();
    const joining = client.join("Ben", { signal: controller.signal });
    await asked;
    controller.abort();
    await expect(joining).rejects.toMatchObject({ code: StatusCode.CANCELLED });
    await firstConnection.close();
    await sleep(PAST_SPACING_MS);
    expect(await client.join("Ben")).toBe(0n);
  });
});
