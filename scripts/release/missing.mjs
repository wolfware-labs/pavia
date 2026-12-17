import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleepFor } from "node:timers/promises";

import { VERSION, commandLine, usageError } from "./cli.mjs";
import { workspaceMembers } from "./crates.mjs";

const CRATES_READ_INTERVAL_MS = 1_000;
const CRATES_HEADERS = { "user-agent": "release-publisher/1.0" };
const LOGIN = /^[a-zA-Z0-9_-]+(?::[a-zA-Z0-9_-]+)*$/;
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
    if (response.status === 200) return await response.text();
  } catch (error) {
    throw new RegistryError(`${url} could not be read: ${error.message}`, { cause: error });
  }
  response.body?.cancel().catch(() => {});
  if (response.status === 404) return null;
  throw new RegistryError(`${url} answered ${response.status}`);
}

function parseJson(text, url, what) {
  try {
    return JSON.parse(text);
  } catch (error) {
    throw new RegistryError(`${url} holds ${what} that is not JSON`, { cause: error });
  }
}

export async function readCrateIndex({ names, version, fetch = globalThis.fetch, index = CRATES_INDEX }) {
  const missing = [];
  const listed = new Set();
  for (const name of names) {
    const url = `${index}/${indexPath(name)}`;
    const body = await read(fetch, url);
    if (body === null) {
      missing.push(name);
      continue;
    }
    listed.add(name);
    const versions = body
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
  return { missing, listed };
}

async function* crateReads({
  names, api = CRATES_API, fetch = globalThis.fetch, timeoutMs = TIMEOUT_MS, sleep = sleepFor, waitFirst = false,
}, endpoint) {
  const gaps = waitFirst ? names.length : Math.max(0, names.length - 1);
  const signal = AbortSignal.timeout(timeoutMs + gaps * CRATES_READ_INTERVAL_MS);
  for (const [index, name] of names.entries()) {
    if (waitFirst || index > 0) await sleep(CRATES_READ_INTERVAL_MS, undefined, { signal });
    const url = `${api}/crates/${encodeURIComponent(name)}/${endpoint}`;
    yield { name, url, body: await read(fetch, url, CRATES_HEADERS, "error", signal) };
  }
}

export async function crateVersionsMissing({ version, ...options }) {
  const missing = [];
  for await (const { name, body } of crateReads(options, encodeURIComponent(version))) {
    if (body === null) missing.push(name);
  }
  return missing;
}

export function parseOwners(text) {
  const lines = text.split("\n");
  if (lines.pop() !== "" || !lines.length) {
    throw new Error("owners.txt must contain at least one login and end with a newline");
  }
  lines.forEach((line, index) => {
    if (!LOGIN.test(line)) throw new Error(`owners.txt line ${index + 1}: expected one login`);
  });
  return lines;
}

function readOwners() {
  return parseOwners(readFileSync(new URL("./owners.txt", import.meta.url), "utf8"));
}

export async function foreignOwners(options) {
  const { listed } = options;
  if (!(listed instanceof Set)) throw new TypeError("listed must be a Set of crate names");
  const { expected = readOwners() } = options;
  const foreign = [];
  for await (const { name, url, body } of crateReads(options, "owners")) {
    if (body === null) {
      if (listed.has(name)) throw new RegistryError(`the owners of ${name} are missing though the registry lists it`);
      continue;
    }
    const users = parseJson(body, url, "an owner list")?.users;
    if (!Array.isArray(users) || users.length === 0 ||
        users.some((user) => typeof user?.login !== "string" || !LOGIN.test(user.login))) {
      throw new RegistryError(`${url} did not return a nonempty list of owner logins`);
    }
    const logins = users.map((user) => user.login).filter((login) => !expected.includes(login));
    if (logins.length) foreign.push({ name, logins });
  }
  return foreign;
}

export async function checkOwners(options) {
  const foreign = await foreignOwners(options);
  if (foreign.length) {
    const details = foreign.map(({ name, logins }) => `${name}: ${logins.join(", ")}`);
    throw new RegistryError(`Unexpected crates.io owners for ${details.join("; ")}`);
  }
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
  const { api, index, registry } = registriesFrom(env);
  const names = publishableCratesAt(cwd, env, ref);
  const { missing: crates, listed } = await readCrateIndex({ names, version, fetch, index });
  await checkOwners({ names, listed, api, fetch });
  return {
    crates,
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
  const { api, index, registry } = registriesFrom(process.env);
  try {
    let missing = [];
    if (kind === "crates") {
      const names = publishableCrates(process.cwd());
      const { missing: crates, listed } = await readCrateIndex({ names, version, index });
      await checkOwners({ names, listed, api });
      missing = crates;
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
