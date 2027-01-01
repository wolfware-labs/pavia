import { CloseCode, connect, type Ending, type Welcome } from "@pavia/client";
import { PeerClient, registerPeerHandlers } from "./contract.js";
import { summarize, type EndingSummary } from "./ending.js";

const ASK_TIMEOUT_MS = 10_000;

/** Result of {@link session} with the negotiated version as a decimal string. */
export interface SessionRun {
  version: string;
  codec: Welcome["codec"];
  ending: EndingSummary;
}

/** Result of {@link ask} with the prompts received by each handler. */
export interface AskRun {
  codec: Welcome["codec"];
  confirmed: string[];
  notified: string[];
  answer: boolean;
  ending: EndingSummary;
}

/** Open a CBOR session and close it after the welcome. */
export async function session(url: string): Promise<SessionRun> {
  const connection = await connect(url, { codecs: ["cbor"] });
  const { version, codec } = connection.welcome;
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { version: version.toString(), codec, ending: summarize(ending) };
}

/** Answer the server call and wait for its notification before closing. */
export async function ask(url: string): Promise<AskRun> {
  const confirmed: string[] = [];
  const notified: string[] = [];
  let received!: () => void;
  const notification = new Promise<void>((resolve) => {
    received = resolve;
  });
  const handlers = registerPeerHandlers({
    confirm(prompt) {
      confirmed.push(prompt);
      return prompt === "proceed?";
    },
    told(text) {
      notified.push(text);
      received();
    },
  });
  const connection = await connect(url, { codecs: ["cbor"], handlers });
  const { codec } = connection.welcome;
  let timer: number | undefined;
  let answer: boolean;
  let ending: Ending;
  try {
    const deadline = new Promise<never>((_, reject) => {
      timer = window.setTimeout(() => reject(new Error("peer/ask did not complete")), ASK_TIMEOUT_MS);
    });
    [answer] = await Promise.race([
      Promise.all([new PeerClient(connection).ask("proceed?"), notification]),
      deadline,
    ]);
  } finally {
    window.clearTimeout(timer);
    ending = await connection.close(CloseCode.NORMAL, "done");
  }
  return { codec, confirmed, notified, answer, ending: summarize(ending) };
}
