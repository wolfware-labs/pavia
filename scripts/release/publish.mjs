import { spawn as spawnChild } from "node:child_process";
import { readFileSync } from "node:fs";
import { setTimeout as sleepFor } from "node:timers/promises";

import { VERSION, commandLine, usageError } from "./cli.mjs";
import { crateVersionsMissing, npmMissing, registriesFrom } from "./missing.mjs";

export const MAX_WAIT_MS = 10 * 60_000;
const REREAD_TIMEOUT_MS = 30_000;
const GRACE_MS = 5_000;

const CHILD_TIMEOUT_MS = 10 * 60_000;
const MAX_STDERR_BYTES = 8 * 1024 * 1024;

const CHILD_GRACE_MS = 5_000;

export async function runPublish(tool, args, spawn = spawnChild) {
  return new Promise((resolve, reject) => {
    const child = spawn(tool, args, { stdio: ["ignore", "inherit", "pipe"] });
    let cause;
    child.on("error", (error) => { cause ??= error; });
    let settled = false;
    let timedOut = false;
    let truncated = false;
    let size = 0;
    const chunks = [];
    let killTimer;
    const timeout = setTimeout(() => {
      timedOut = true;
      killTimer = setTimeout(() => child.kill("SIGKILL"), CHILD_GRACE_MS);
      child.kill("SIGTERM");
    }, CHILD_TIMEOUT_MS);

    child.stderr.on("data", (data) => {
      process.stderr.write(data);
      chunks.push(data);
      size += data.length;
      if (size <= MAX_STDERR_BYTES) return;
      truncated = true;
      while (size - chunks[0].length >= MAX_STDERR_BYTES) size -= chunks.shift().length;
      chunks[0] = chunks[0].subarray(size - MAX_STDERR_BYTES);
      size = MAX_STDERR_BYTES;
    });

    function finish(status, signal) {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      clearTimeout(killTimer);
      if (status === 0 && !timedOut && !signal && !cause) return resolve();
      const reason = timedOut ? "timed out" : cause?.code ?? (signal ? "terminated" : `failed (${status})`);
      const cut = truncated ? ` (stderr truncated to the last ${MAX_STDERR_BYTES} bytes)` : "";
      const error = new Error(`${tool} publish ${reason}${signal ? ` (${signal})` : ""}${cut}`, { cause });
      reject(Object.assign(error, { status, signal, timedOut, stderr: Buffer.concat(chunks, size).toString() }));
    }
    child.once("close", finish);
  });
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
  if (!/\(status 429 Too Many Requests\)/i.test(stderr)) return null;
  const date = /\btry again after (\w{3}, \d{2} \w{3} \d{4} \d{2}:\d{2}:\d{2} GMT)\b/i.exec(stderr)?.[1];
  if (!date) return null;
  const time = Date.parse(date);
  return new Date(time).toUTCString() === date ? time : null;
}

export async function publishCrates({ names, version, api, fetch, run = runPublish, now = Date.now, sleep = sleepFor }) {
  let remaining = MAX_WAIT_MS;
  while (true) {
    const missing = await crateVersionsMissing({ names, version, api, fetch });
    if (!missing.length) return;
    try {
      await run("cargo", ["publish", "--no-verify", "--locked", "--allow-dirty", ...missing.flatMap((name) => ["-p", name])]);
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
    await run("npm", ["publish", tarball, "--tag", "latest", "--access", "public", "--provenance", "--ignore-scripts"]);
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
