import { ConnectError, type Connection, connect, type ConnectOptions } from "@pavia/client";
import { showFrames } from "./frame-log.js";
import { type ReportFrame, tappedWebSocket } from "./wire-tap.js";

type ElementClass<T extends Element> = abstract new (...args: never[]) => T;

/**
 * The element of `root` that `selector` names, as an instance of `type`. It throws when index.html has none, or one
 * of another class, naming the selector and the class.
 */
export function part(root: ParentNode, selector: string): HTMLElement;
export function part<T extends Element>(root: ParentNode, selector: string, type: ElementClass<T>): T;
export function part(root: ParentNode, selector: string, type: ElementClass<Element> = HTMLElement): Element {
  const found = root.querySelector(selector);
  if (found === null) throw new Error(`index.html has no element matching "${selector}" where the page looks for it`);
  if (!(found instanceof type)) throw new Error(`the element matching "${selector}" is not a ${type.name}`);
  return found;
}

const ended = new WeakSet<HTMLElement>();

function writeResult(section: HTMLElement, text: string): void {
  part(section, "[data-result]").textContent = text;
}

/**
 * Writes `text` to the panel's result line, which a screen reader announces. It writes nothing once the panel's
 * session has ended, so a call that fails with it cannot overwrite the line that says so.
 */
export function showResult(section: HTMLElement, text: string): void {
  if (!ended.has(section)) writeResult(section, text);
}

/**
 * Opens the panel's own connection to the server on the page's origin, logs every frame it sends and
 * receives in the panel's list, and enables the panel's controls. It resolves to `undefined` when the
 * server cannot be reached, and the panel then says the session ended. Its controls are disabled again
 * when the session ends later. `observe` hears each frame too, after the log.
 */
export async function openPanel(
  section: HTMLElement,
  options: ConnectOptions = {},
  observe: ReportFrame = () => undefined,
): Promise<Connection | undefined> {
  const url = new URL("/rt", location.href);
  url.protocol = url.protocol.replace("http", "ws");
  const log = showFrames(part(section, "[data-log]", HTMLOListElement));
  showResult(section, "Connecting to the server...");
  try {
    const connection = await connect(url, {
      caps: ["streams"],
      ...options,
      WebSocket: tappedWebSocket((frame) => {
        log(frame);
        observe(frame);
      }),
    });
    connection.addEventListener("close", () => endSession(section));
    part(section, "fieldset", HTMLFieldSetElement).disabled = false;
    showResult(section, "Connected.");
    return connection;
  } catch (error) {
    if (!(error instanceof ConnectError)) throw error;
    endSession(section);
    return undefined;
  }
}

function endSession(section: HTMLElement): void {
  ended.add(section);
  part(section, "fieldset", HTMLFieldSetElement).disabled = true;
  writeResult(section, "Session ended, reload the page");
}
