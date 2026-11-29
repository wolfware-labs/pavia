import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const VECTORS = fileURLToPath(new URL("../../../../../vectors/", import.meta.url));

/** A parsed vector document. */
export type VectorDoc = Record<string, unknown>;

/** One vector file of a kind: its file name and its parsed document. */
export interface VectorFile {
  readonly file: string;
  readonly doc: VectorDoc;
}

/** The `.json` files of `vectors/<kind>/`, sorted by file name, each with its parsed document. */
export function files(kind: string): VectorFile[] {
  return readdirSync(VECTORS + kind)
    .filter((f) => f.endsWith(".json"))
    .sort()
    .map((file) => ({ file, doc: JSON.parse(readFileSync(`${VECTORS}${kind}/${file}`, "utf8")) as VectorDoc }));
}
