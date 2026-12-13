import { parseArgs } from "node:util";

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
