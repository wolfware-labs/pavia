import { StatusError } from "@pavia/client";
import { ChatClient } from "./contract.js";
import { Lines } from "./lines.js";
import { openPanel, part, showResult } from "./panel.js";

function addLine(conversation: HTMLElement, text: string): void {
  const item = document.createElement("li");
  item.textContent = text;
  conversation.append(item);
  item.scrollIntoView({ block: "nearest" });
}

/** The bidirectional stream: each submitted line is pushed into one `chat/echo` call and comes back on it. */
export async function mountChat(section: HTMLElement): Promise<void> {
  const connection = await openPanel(section);
  if (connection === undefined) return;
  const chat = new ChatClient(connection);
  const message = part(section, "input", HTMLInputElement);
  const conversation = part(section, "[data-lines]");
  let open: Lines | undefined;
  const sentAt: number[] = [];

  async function converse(lines: Lines): Promise<void> {
    try {
      for await (const echoed of chat.echo(lines)) {
        const sent = sentAt.shift() ?? performance.now();
        addLine(conversation, `Server: ${echoed} (${Math.round(performance.now() - sent)} ms)`);
      }
    } catch (error) {
      if (!(error instanceof StatusError)) throw error;
      showResult(section, `The server ended the call: ${error.message}. Send another line to start a new one.`);
    } finally {
      lines.end();
      if (open === lines) open = undefined;
    }
  }

  part(section, "form", HTMLFormElement).addEventListener("submit", (event) => {
    event.preventDefault();
    if (message.value === "") return;
    if (open === undefined) {
      open = new Lines();
      sentAt.length = 0;
      showResult(section, "The echo call is open.");
      void converse(open);
    }
    sentAt.push(performance.now());
    addLine(conversation, `You: ${message.value}`);
    open.push(message.value);
    message.value = "";
  });
}
