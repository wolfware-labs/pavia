/** How many lines the frame log, the conversation and the notices each keep; the oldest are dropped. */
export const MAX_LINES = 200;

/** The part of an element that `dropOldest` uses. */
export interface Trimmable {
  readonly childElementCount: number;
  readonly firstElementChild: { remove(): void } | null;
}

/** Removes the first children of `list` until `max` are left. */
export function dropOldest(list: Trimmable, max: number = MAX_LINES): void {
  while (list.childElementCount > max) {
    const oldest = list.firstElementChild;
    if (oldest === null) return;
    oldest.remove();
  }
}

/** Appends a line to `list` with the class `className` when it has one, and drops the oldest past `MAX_LINES`. */
export function appendLine(list: HTMLElement, text: string, className?: string): HTMLLIElement {
  const item = document.createElement("li");
  if (className !== undefined) item.className = className;
  item.textContent = text;
  list.append(item);
  dropOldest(list);
  return item;
}

/** Shows each text as a line of `list`, the newest at the bottom, and keeps only the newest `MAX_LINES`. */
export function showList(list: HTMLElement): (text: string) => void {
  return (text) => appendLine(list, text).scrollIntoView({ block: "nearest" });
}
