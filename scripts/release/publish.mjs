import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { setTimeout } from "node:timers/promises";

import { VERSION, commandLine, usageError } from "./cli.mjs";
import { crateVersionsMissing, npmMissing, registriesFrom } from "./missing.mjs";

export const MAX_WAIT_MS = 10 * 60_000;
const REREAD_TIMEOUT_MS = 30_000;
const GRACE_MS = 5_000;

const CHILD_TIMEOUT_MS = 10 * 60_000;
const MAX_STDERR_BYTES = 8 * 1024 * 1024;

export function runPublish(tool, args, spawn = spawnSync) {
  const result = spawn(tool, args, {
    encoding: "utf8",
    stdio: ["ignore", "inherit", "pipe"],
    timeout: CHILD_TIMEOUT_MS,
    killSignal: "SIGKILL",
    maxBuffer: MAX_STDERR_BYTES,
  });
  if (result.stderr) process.stderr.write(result.stderr);
  if (result.error || result.signal) {
    const reason = result.error?.code === "ETIMEDOUT" ? "timed out" : result.error?.code ?? "terminated";
    const signal = result.signal ? ` (${result.signal})` : "";
    throw new Error(`${tool} publish ${reason}${signal}`, { cause: result.error });
  }
  if (result.status !== 0) {
    const error = new Error(`${tool} publish failed (${result.status})`);
    error.stderr = result.stderr;
    error.status = result.status;
    throw error;
  }
}

async function reread(error, lookup) {
  if (!(error.status > 0)) throw error;
  try {
    return await lookup(AbortSignal.timeout(REREAD_TIMEOUT_MS));
  } catch (cause) {
    error.cause = cause;
    throw error;
  }
}

function retryTime(stderr) {
  if (!/\b(?:got\s+429|429\s+Too Many Requests)\b/i.test(stderr)) return null;
  const date = /\btry again after (\w{3}, \d{2} \w{3} \d{4} \d{2}:\d{2}:\d{2} GMT)\b/i.exec(stderr)?.[1];
  if (!date) return null;
  const time = Date.parse(date);
  return new Date(time).toUTCString() === date ? time : null;
}

export async function publishCrates({ names, version, api, fetch, run = runPublish, now = Date.now, sleep = setTimeout }) {
  let remaining = MAX_WAIT_MS;
  while (true) {
    const missing = await crateVersionsMissing({ names, version, api, fetch });
    if (!missing.length) return;
    try {
      run("cargo", ["publish", "--no-verify", "--locked", "--allow-dirty", ...missing.flatMap((name) => ["-p", name])]);
      return;
    } catch (error) {
      const outstanding = await reread(error, (signal) =>
        crateVersionsMissing({ names: missing, version, api, fetch, signal }));
      if (!outstanding.length) return;
      const retryAt = retryTime(error.stderr);
      if (retryAt === null) throw error;
      const delay = Math.max(0, retryAt - now()) + GRACE_MS;
      if (delay > remaining) {
        throw new Error(`${outstanding.join(", ")}: crates.io retry exceeds the total wait limit of ${MAX_WAIT_MS / 1000}s`,
          { cause: error });
      }
      remaining -= delay;
      console.log(`waiting ${delay / 1000}s before retrying crates.io`);
      await sleep(delay);
    }
  }
}

export async function publishNpm({ version, tarball, registry, fetch, run = runPublish }) {
  try {
    run("npm", ["publish", tarball, "--tag", "latest", "--access", "public", "--provenance", "--ignore-scripts"]);
  } catch (error) {
    if (await reread(error, (signal) => npmMissing({ version, registry, fetch, signal }))) throw error;
    console.log(`npm already has version ${version}`);
  }
}

if (import.meta.main) {
  const usage = "publish.mjs <crates|npm> <version> <missing-crates-file|tarball>";
  const { positionals: [kind, version, file] } = commandLine(usage, {}, 3);
  if (!["crates", "npm"].includes(kind) || !VERSION.test(version)) usageError(usage, "invalid package kind or version");
  const { api, registry } = registriesFrom(process.env);
  try {
    if (kind === "crates") {
      const names = readFileSync(file, "utf8").split("\n").filter(Boolean);
      await publishCrates({ names, version, api });
    } else {
      await publishNpm({ version, tarball: file, registry });
    }
  } catch (error) {
    console.error(error.message);
    if (error.cause) console.error(error.cause.message);
    process.exitCode = 1;
  }
}
