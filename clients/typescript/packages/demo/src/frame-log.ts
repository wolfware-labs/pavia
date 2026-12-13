import type { ReportFrame, TappedFrame } from "./wire-tap.js";

/** How many lines a panel's log keeps; the dashboard runs for minutes, so the oldest lines are dropped. */
export const MAX_LOG_LINES = 200;

/** One frame as a line: who sent it, its type, its stream, the method of a CALL or NOTIFY, and its size. */
export function describeFrame({ direction, stream, type, bytes, method }: TappedFrame): string {
  const place = stream === undefined ? "" : ` #${stream}`;
  const named = method === undefined ? "" : ` ${method}`;
  return `${direction} ${type}${place}${named}, ${bytes} ${bytes === 1 ? "byte" : "bytes"}`;
}

/** The newest `max` of `lines`. */
export function capLines<T>(lines: readonly T[], max: number = MAX_LOG_LINES): T[] {
  return lines.slice(-max);
}

/** Shows each reported frame as a line of `list`, the newest at the bottom. */
export function showFrames(list: HTMLOListElement): ReportFrame {
  let lines: { direction: string; text: string }[] = [];
  return (frame) => {
    lines = capLines([...lines, { direction: frame.direction, text: describeFrame(frame) }]);
    list.replaceChildren(
      ...lines.map(({ direction, text }) => {
        const item = document.createElement("li");
        item.className = direction;
        item.textContent = text;
        return item;
      }),
    );
  };
}

/** Shows each text as a line of `list`, the newest at the bottom, and keeps only the newest `MAX_LOG_LINES`. */
export function showList(list: HTMLElement): (text: string) => void {
  let lines: string[] = [];
  return (text) => {
    lines = capLines([...lines, text]);
    list.replaceChildren(
      ...lines.map((line) => {
        const item = document.createElement("li");
        item.textContent = line;
        return item;
      }),
    );
    list.lastElementChild?.scrollIntoView({ block: "nearest" });
  };
}
