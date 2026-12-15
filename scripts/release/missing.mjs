import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleepFor } from "node:timers/promises";

import { VERSION, commandLine, usageError } from "./cli.mjs";
import { workspaceMembers } from "./crates.mjs";

const CRATES_READ_INTERVAL_MS = 1_000;
const CRATES_API = "https://crates.io/api/v1";
export const CRATES_INDEX = "https://index.crates.io";
export const NPM_REGISTRY = "https://registry.npmjs.org";
export const NPM_PACKAGE = "@pavia/client";

const TIMEOUT_MS = 30_000;

export class RegistryError extends Error {
  name = "RegistryError";
}

export function registriesFrom(env) {
  return {
    api: env.PAVIA_CRATES_API ?? CRATES_API,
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

async function read(fetch, url, headers = {}, redirect = "follow", signal = AbortSignal.timeout(TIMEOUT_MS)) {
  let response;
  try {
    response = await fetch(url, { headers, redirect, signal });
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

export async function crateVersionsMissing({
  names, version, api = CRATES_API, fetch = globalThis.fetch, timeoutMs = TIMEOUT_MS, sleep = sleepFor,
}) {
  const signal = AbortSignal.timeout(timeoutMs + Math.max(0, names.length - 1) * CRATES_READ_INTERVAL_MS);
  const missing = [];
  for (const [index, name] of names.entries()) {
    if (index > 0) await sleep(CRATES_READ_INTERVAL_MS, undefined, { signal });
    const url = `${api}/crates/${encodeURIComponent(name)}/${encodeURIComponent(version)}`;
    if (await read(fetch, url, { "user-agent": "release-publisher/1.0" }, "error", signal) === null) missing.push(name);
  }
  return missing;
}

export async function npmMissing({ version, fetch = globalThis.fetch, registry = NPM_REGISTRY, name = NPM_PACKAGE, signal }) {
  const url = `${registry}/${name.replace("/", "%2f")}/${encodeURIComponent(version)}`;
  return (await read(fetch, url, {}, "error", signal)) === null;
}

async function githubMissing({ env, version, fetch = globalThis.fetch }) {
  const { GITHUB_API_URL = "https://api.github.com", GITHUB_REPOSITORY, GH_TOKEN } = env;
  if (!GITHUB_REPOSITORY || !GH_TOKEN) {
    throw new RegistryError("GITHUB_REPOSITORY and GH_TOKEN are required to check the GitHub release");
  }
  const tag = `v${version}`;
  const url = `${GITHUB_API_URL}/repos/${GITHUB_REPOSITORY}/releases/tags/${tag}`;
  const headers = { accept: "application/vnd.github+json", authorization: `Bearer ${GH_TOKEN}` };
  const body = await read(fetch, url, headers, "error");
  if (body === null) return true;
  if (parseJson(body, url, "a release").tag_name !== tag) {
    throw new RegistryError(`${url} did not return the release for ${tag}`);
  }
  return false;
}

export function publishableCrates(cwd, env = process.env) {
  return workspaceMembers(cwd, env)
    .filter((member) => member.publishable)
    .map((member) => member.name)
    .sort();
}

export function publishableCratesAt(cwd, env, ref) {
  const dir = mkdtempSync(join(tmpdir(), "pavia-tree-"));
  try {
    const archive = join(dir, "tree.tar");
    const tree = join(dir, "tree");
    execFileSync("git", ["archive", "--format=tar", "-o", archive, ref], { cwd, env });
    mkdirSync(tree);
    execFileSync("tar", ["-xf", archive, "-C", tree]);
    return publishableCrates(tree, env);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export async function missingForTag({ cwd, env, version, ref, fetch = globalThis.fetch }) {
  const { index, registry } = registriesFrom(env);
  const names = publishableCratesAt(cwd, env, ref);
  return {
    crates: await missingCrates({ names, version, fetch, index }),
    npm: await npmMissing({ version, fetch, registry }),
    githubRelease: await githubMissing({ env, version, fetch }),
  };
}

if (import.meta.main) {
  const usage = "missing.mjs <crates|npm|github> <version>";
  const { positionals } = commandLine(usage, {}, 2);
  const [kind, version] = positionals;
  if (!["crates", "npm", "github"].includes(kind)) {
    usageError(usage, `${JSON.stringify(kind)} is not crates, npm or github`);
  }
  if (!VERSION.test(version)) {
    usageError(usage, `${JSON.stringify(version)} is not a version`);
  }
  const { index, registry } = registriesFrom(process.env);
  try {
    let missing = [];
    if (kind === "crates") {
      const names = publishableCrates(process.cwd());
      missing = await missingCrates({ names, version, index });
    } else if (kind === "npm") {
      if (await npmMissing({ version, registry })) missing.push(NPM_PACKAGE);
    } else if (await githubMissing({ env: process.env, version })) {
      missing.push(`v${version}`);
    }
    process.stdout.write(missing.map((name) => `${name}\n`).join(""));
  } catch (error) {
    console.error(`missing: ${error.message}`);
    process.exit(1);
  }
}
