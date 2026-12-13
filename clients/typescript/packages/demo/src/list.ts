/** How many lines the frame log, the conversation and the notices each keep; the oldest are dropped. */
export const MAX_LINES = 200;

/** The newest `max` of `lines`. */
export function capLines<T>(lines: readonly T[], max: number = MAX_LINES): T[] {
  return lines.slice(-max);
}

/** Shows each text as a line of `list`, the newest at the bottom, and keeps only the newest `MAX_LINES`. */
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
