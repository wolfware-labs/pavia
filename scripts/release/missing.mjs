import { execFileSync } from "node:child_process";

import { commandLine, usageError } from "./cli.mjs";
import { VERSION } from "./stamp.mjs";

export const CRATES_INDEX = "https://index.crates.io";
export const NPM_REGISTRY = "https://registry.npmjs.org";
export const NPM_PACKAGE = "@pavia/client";

const TIMEOUT_MS = 30_000;
const METADATA_MAX_BYTES = 64 * 1024 * 1024;

export class RegistryError extends Error {
  name = "RegistryError";
}

export function registriesFrom(env) {
  return {
    index: env.PAVIA_CRATES_INDEX ?? CRATES_INDEX,
    registry: env.PAVIA_NPM_REGISTRY ?? NPM_REGISTRY,
  };
}

export function indexPath(name) {
  const lower = name.toLowerCase();
  switch (lower.length) {
    case 1:
      return `1/${lower}`;
    case 2:
      return `2/${lower}`;
    case 3:
      return `3/${lower[0]}/${lower}`;
    default:
      return `${lower.slice(0, 2)}/${lower.slice(2, 4)}/${lower}`;
  }
}

async function read(fetch, url, headers = {}) {
  let response;
  try {
    response = await fetch(url, { headers, signal: AbortSignal.timeout(TIMEOUT_MS) });
  } catch (error) {
    throw new RegistryError(`${url} could not be read: ${error.message}`, { cause: error });
  }
  if (response.status === 404) {
    response.body?.cancel().catch(() => {});
    return null;
  }
  if (response.status !== 200) {
    response.body?.cancel().catch(() => {});
    throw new RegistryError(`${url} answered ${response.status}`);
  }
  return response.text();
}

function parseJson(text, url, what) {
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new RegistryError(`${url} holds ${what} that is not JSON`, { cause: error });
  }
}

export async function missingCrates({ names, version, fetch = globalThis.fetch, index = CRATES_INDEX }) {
  const missing = [];
  for (const name of names) {
    const url = `${index}/${indexPath(name)}`;
    const body = await read(fetch, url);
    const versions =
      body === null
        ? []
        : body
            .split("\n")
            .filter((line) => line !== "")
            .map((line) => {
              const { vers } = parseJson(line, url, "a line");
              if (typeof vers !== "string") {
                throw new RegistryError(`${url} holds a line with no version`);
              }
              return vers;
            });
    if (!versions.includes(version)) {
      missing.push(name);
    }
  }
  return missing;
}

export async function npmMissing({ version, fetch = globalThis.fetch, registry = NPM_REGISTRY, name = NPM_PACKAGE }) {
  const url = `${registry}/${name.replace("/", "%2f")}`;
  const body = await read(fetch, url, { accept: "application/vnd.npm.install-v1+json" });
  if (body === null) {
    return true;
  }
  const { versions } = parseJson(body, url, "the package");
  if (typeof versions !== "object" || versions === null) {
    throw new RegistryError(`${url} lists no versions object`);
  }
  return !Object.hasOwn(versions, version);
}

export function publishableCrates(cwd, env = process.env) {
  const output = execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
    cwd,
    env,
    encoding: "utf8",
    maxBuffer: METADATA_MAX_BYTES,
  });
  return JSON.parse(output)
    .packages.filter((p) => p.publish === null || p.publish.length > 0)
    .map((p) => p.name)
    .sort();
}

export async function isPublished({ cwd, env, version, fetch = globalThis.fetch }) {
  const { index, registry } = registriesFrom(env);
  const crates = await missingCrates({ names: publishableCrates(cwd, env), version, fetch, index });
  return crates.length === 0 && !(await npmMissing({ version, fetch, registry }));
}

if (import.meta.main) {
  const usage = "missing.mjs <crates|npm> <version>";
  const { positionals } = commandLine(usage, {}, 2);
  const [kind, version] = positionals;
  if (kind !== "crates" && kind !== "npm") {
    usageError(usage, `${JSON.stringify(kind)} is not crates or npm`);
  }
  if (!VERSION.test(version)) {
    usageError(usage, `${JSON.stringify(version)} is not a version`);
  }
  const { index, registry } = registriesFrom(process.env);
  try {
    const missing =
      kind === "crates"
        ? await missingCrates({ names: publishableCrates(process.cwd()), version, index })
        : (await npmMissing({ version, registry })) ? [NPM_PACKAGE] : [];
    process.stdout.write(missing.map((name) => `${name}\n`).join(""));
  } catch (error) {
    console.error(`missing: ${error.message}`);
    process.exit(1);
  }
}
