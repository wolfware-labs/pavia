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
export function capLines(lines: readonly string[], max: number = MAX_LOG_LINES): string[] {
  return lines.slice(-max);
}

/** Shows each reported frame as a line of `list`, the newest at the bottom. */
export function showFrames(list: HTMLOListElement): ReportFrame {
  let lines: { direction: string; text: string }[] = [];
  return (frame) => {
    lines = lines.concat({ direction: frame.direction, text: describeFrame(frame) }).slice(-MAX_LOG_LINES);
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
