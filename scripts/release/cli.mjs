import { parseArgs } from "node:util";

export const VERSION = /^\d+\.\d+\.\d+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$/;
export const RELEASE_TAG = /^v\d+\.\d+\.\d+$/;
export const BRANCH = /^[A-Za-z0-9][A-Za-z0-9._/-]*$/;

export function commandLine(usage, options, positionals = 0) {
  let parsed;
  try {
    parsed = parseArgs({ options, allowPositionals: positionals > 0 });
  } catch (error) {
    usageError(usage, error.message);
  }
  if (parsed.positionals.length !== positionals) {
    usageError(usage, `expected ${positionals} arguments, got ${parsed.positionals.length}`);
  }
  return parsed;
}

export function usageError(usage, reason) {
  console.error(`${reason}\nusage: ${usage}`);
  process.exit(2);
}
