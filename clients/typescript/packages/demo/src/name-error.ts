import type { NameError } from "./contract.js";

/** What to tell the person when the server refuses a name, from the typed detail of its error. */
export function reason(error: { readonly detail: NameError | undefined; readonly message: string }): string {
  const detail = error.detail;
  switch (detail?.kind) {
    case "Empty":
      return "Type a name first: the name is empty.";
    case "TooLong":
      return `That name is too long: at most ${detail.value.max} characters.`;
    case undefined:
      return error.message;
    default:
      return detail satisfies never;
  }
}
