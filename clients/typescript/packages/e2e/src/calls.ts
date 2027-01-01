import { CloseCode, connect, type Ending } from "@pavia/client";
import { PeerClient, registerPeerHandlers } from "./contract.js";

export async function session(url: string) {
  const connection = await connect(url, { codecs: ["cbor"] });
  const { version, codec } = connection.welcome;
  const ending = await connection.close(CloseCode.NORMAL, "done");
  return { version: version.toString(), codec, ending };
}

export async function ask(url: string) {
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
      timer = window.setTimeout(() => reject(new Error("peer/ask did not complete")), 10_000);
    });
    [answer] = await Promise.race([
      Promise.all([new PeerClient(connection).ask("proceed?"), notification]),
      deadline,
    ]);
  } finally {
    window.clearTimeout(timer);
    ending = await connection.close(CloseCode.NORMAL, "done");
  }
  return { codec, confirmed, notified, answer, ending };
}
