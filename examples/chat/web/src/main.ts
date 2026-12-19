import { CloseCode, connect, ConnectError, StatusCode, StatusError } from "@pavia/client";
import { ChatClient, CONTRACT, registerChatHandlers } from "./contract.js";

const MAX_MESSAGES = 200;
const welcome = document.querySelector<HTMLElement>("#welcome")!;
const chat = document.querySelector<HTMLElement>("#chat")!;
const result = document.querySelector("output")!;
const credential = document.querySelector<HTMLInputElement>("#credential")!;
const room = document.querySelector("select")!;
const toggle = document.querySelector<HTMLButtonElement>("#toggle")!;
const message = document.querySelector<HTMLInputElement>("#message")!;
const recipient = document.querySelector<HTMLInputElement>("#recipient")!;
const privateMessage = document.querySelector<HTMLInputElement>("#private")!;
const log = document.querySelector<HTMLElement>("[role=log]")!;

function receive(label: string, text: string): void {
  const entry = document.createElement("p");
  const author = document.createElement("strong");
  author.textContent = label;
  const content = document.createElement("span");
  content.textContent = text;
  entry.append(author, content);
  log.append(entry);
  while (log.childElementCount > MAX_MESSAGES) log.firstElementChild!.remove();
  log.scrollTop = log.scrollHeight;
}

function failure(error: unknown): string {
  if (
    error instanceof ConnectError &&
    error.ending.kind === "rejected" &&
    error.ending.code === CloseCode.UNAUTHENTICATED
  ) {
    return "UNAUTHENTICATED";
  }
  if (error instanceof StatusError) {
    const status = Object.entries(StatusCode).find(([, code]) => code === error.code);
    return `${status?.[0] ?? "UNKNOWN"}: ${error.message}`;
  }
  return "Connection failed. Check the server and try again.";
}

function submit(id: string, action: () => Promise<string>): void {
  const form = document.querySelector<HTMLFormElement>(id)!;
  const controls = form.querySelectorAll<HTMLInputElement | HTMLButtonElement | HTMLSelectElement>(
    "input, button, select",
  );
  const button = form.querySelector("button")!;
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (button.disabled) return;
    controls.forEach((control) => { control.disabled = true; });
    result.textContent = "Working…";
    try {
      result.textContent = await action();
    } catch (error) {
      result.textContent = failure(error);
    } finally {
      controls.forEach((control) => { control.disabled = false; });
    }
  });
}

submit("#signin", async () => {
  const url = new URL("/rt", location.href);
  url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
  const handlers = registerChatHandlers({
    message: ({ room, from, text }) => receive(`#${room} · ${from}`, text),
    direct: ({ from, text }) => receive(`Whisper · ${from}`, text),
  });
  const connection = await connect(url, {
    auth: { scheme: "bearer", token: credential.value },
    codecs: ["cbor"],
    contract: CONTRACT,
    handlers,
  });
  credential.value = "";
  const user = connection.welcome.user;
  document.querySelector("#user")!.textContent = user ?? "";
  welcome.hidden = true;
  chat.hidden = false;
  const client = new ChatClient(connection);
  const joined = new Set<string>();
  function showMembership(): void {
    toggle.textContent = joined.has(room.value) ? "Leave" : "Join";
  }
  room.addEventListener("change", showMembership);
  submit("#membership", async () => {
    const name = room.value;
    if (joined.has(name)) {
      await client.leave(name);
      joined.delete(name);
      showMembership();
      return `Left ${name}`;
    }
    if (!(await client.join(name))) return "Could not join the room";
    joined.add(name);
    showMembership();
    return `Joined ${name}`;
  });
  submit("#say", async () => {
    const name = room.value;
    await client.say(name, message.value);
    message.value = "";
    return `Sent to ${name}`;
  });
  submit("#direct", async () => {
    await client.whisper(recipient.value, privateMessage.value);
    privateMessage.value = "";
    return "Whisper accepted";
  });
  connection.addEventListener("close", () => location.reload(), { once: true });
  document.querySelector("#signout")!.addEventListener("click", () => void connection.close());
  return `Signed in as ${user}`;
});
