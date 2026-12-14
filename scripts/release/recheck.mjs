import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";

import { SIGNERS, tagProblem } from "./check-tag.mjs";
import { RELEASE_TAG, commandLine } from "./cli.mjs";

function git(...args) {
  return execFileSync("git", args, { encoding: "utf8", timeout: 60_000 }).trimEnd();
}

function refs(repository) {
  const rows = git("ls-remote", repository, "refs/heads/main", "refs/tags/v*");
  return new Map(rows.split("\n").filter(Boolean).map((row) => {
    const [object, ref] = row.split("\t");
    return [ref, object];
  }));
}

function tagDigest(refs) {
  const rows = [];
  for (const [ref, object] of refs) {
    if (ref.startsWith("refs/tags/")) rows.push(`${object}\t${ref}\n`);
  }
  return createHash("sha256").update(rows.sort().join("")).digest("hex");
}

function requireEqual(what, planned, current) {
  if (planned !== current) throw new Error(`${what}: planned ${planned}, found ${current}. Start a new run.`);
}

function recheck(remote, env) {
  const { PLANNED_HEAD, PLANNED_TAGS, PLANNED_SHA, PLANNED_RESUME, VERSION } = env;
  const tag = `v${VERSION}`;
  if (!RELEASE_TAG.test(tag) || !["true", "false"].includes(PLANNED_RESUME)) {
    throw new Error("invalid planned version or resume flag");
  }
  requireEqual("main", PLANNED_HEAD, remote.get("refs/heads/main"));
  const ref = `refs/tags/${tag}`;
  const object = remote.get(ref);
  const resume = PLANNED_RESUME === "true";
  if (resume && !object) throw new Error(`planned tag ${tag} at ${PLANNED_SHA} is missing from origin`);
  if (object) {
    const target = remote.get(`${ref}^{}`);
    if (!target) throw new Error(`${tag} is not an annotated tag: expected a tag at ${PLANNED_SHA}, found ${object}`);
    requireEqual(`${tag} points at a different commit`, PLANNED_SHA, target);
    requireEqual(`${tag} tag object`, object, git("rev-parse", "--verify", ref));
    const problem = tagProblem({
      cwd: process.cwd(), env, tag, commit: PLANNED_SHA, signers: SIGNERS, branch: "origin/main",
    });
    if (problem) throw new Error(problem);
    if (!resume) {
      remote.delete(ref);
      remote.delete(`${ref}^{}`);
    }
  }
  requireEqual("tag digest", PLANNED_TAGS, tagDigest(remote));
  return Boolean(object);
}

const { values } = commandLine("recheck.mjs [--snapshot]", { snapshot: { type: "boolean" } });
try {
  const remote = refs("origin");
  if (values.snapshot) {
    const digest = tagDigest(remote);
    requireEqual("checkout tag digest", digest, tagDigest(refs(".")));
    console.log(digest);
  } else {
    console.log(`tagged=${recheck(remote, process.env)}`);
  }
} catch (error) {
  console.error(`recheck: ${error.message}`);
  process.exitCode = 1;
}
