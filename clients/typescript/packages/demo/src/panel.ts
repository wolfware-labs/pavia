import { ConnectError, type Connection, connect, type ConnectOptions } from "@pavia/client";
import { showFrames } from "./frame-log.js";
import { type ReportFrame, tappedWebSocket } from "./wire-tap.js";

/** The element of `root` that `selector` names. It throws when index.html has none, naming what is missing. */
export function part<T extends Element = HTMLElement>(root: ParentNode, selector: string): T {
  const found = root.querySelector<T>(selector);
  if (found === null) throw new Error(`index.html has no element matching "${selector}" where the page looks for it`);
  return found;
}

/** Writes `text` to the panel's result line, which a screen reader announces. */
export function showResult(section: HTMLElement, text: string): void {
  part(section, "[data-result]").textContent = text;
}

/** What a panel adds to the client's connect options: a hook that sees each frame after the panel's log does. */
export interface PanelOptions extends ConnectOptions {
  readonly onFrame?: ReportFrame | undefined;
}

/**
 * Opens the panel's own connection to the server on the page's origin, logs every frame it sends and
 * receives in the panel's list, and enables the panel's controls. It resolves to `undefined` when the
 * server cannot be reached, and the panel then says the session ended. Its controls are disabled again
 * when the session ends later.
 */
export async function openPanel(
  section: HTMLElement,
  { onFrame, ...options }: PanelOptions = {},
): Promise<Connection | undefined> {
  const url = new URL("/rt", location.href);
  url.protocol = url.protocol.replace("http", "ws");
  const log = showFrames(part<HTMLOListElement>(section, "[data-log]"));
  showResult(section, "Connecting to the server...");
  try {
    const connection = await connect(url, {
      caps: ["streams"],
      ...options,
      WebSocket: tappedWebSocket((frame) => {
        log(frame);
        onFrame?.(frame);
      }),
    });
    connection.addEventListener("close", () => endSession(section));
    part<HTMLFieldSetElement>(section, "fieldset").disabled = false;
    showResult(section, "Connected.");
    return connection;
  } catch (error) {
    if (!(error instanceof ConnectError)) throw error;
    endSession(section);
    return undefined;
  }
}

function endSession(section: HTMLElement): void {
  part<HTMLFieldSetElement>(section, "fieldset").disabled = true;
  showResult(section, "Session ended, reload the page");
}
