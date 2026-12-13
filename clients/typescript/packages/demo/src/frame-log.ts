import { capLines } from "./list.js";
import type { ReportFrame, TappedFrame } from "./wire-tap.js";

/** One frame as a line: who sent it, its type, its stream, the method of a CALL or NOTIFY, and its size. */
export function describeFrame({ direction, stream, type, bytes, method }: TappedFrame): string {
  const place = stream === undefined ? "" : ` #${stream}`;
  const named = method === undefined ? "" : ` ${method}`;
  return `${direction} ${type}${place}${named}, ${bytes} ${bytes === 1 ? "byte" : "bytes"}`;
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
