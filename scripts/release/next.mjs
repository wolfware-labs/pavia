import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

import { SIGNERS, tagProblem } from "./check-tag.mjs";
import { BRANCH, RELEASE_TAG, VERSION, commandLine, usageError } from "./cli.mjs";
import { NPM_PACKAGE, missingForTag } from "./missing.mjs";

export const ABANDONED = "scripts/release/abandoned.txt";

const SEED = "v0.0.0";
const SIGNATURE_START = /^-----BEGIN (SSH|PGP) SIGNATURE-----$/m;

function git(cwd, env, ...args) {
  return execFileSync("git", args, { cwd, env, encoding: "utf8" });
}

export function releaseTags(cwd, env, commit = "HEAD") {
  return git(cwd, env, "tag", "--list", "v*", "--merged", commit, "--sort=-v:refname")
    .split("\n")
    .filter((name) => RELEASE_TAG.test(name));
}

function endLine(text) {
  return `${text.trimEnd()}\n`;
}

export function isPrerelease(version) {
  return Number(version.split(".")[0]) === 0;
}

export function releaseRules(version) {
  return isPrerelease(version) ? [{ breaking: true, release: "minor" }] : [];
}

export function parseAbandoned(text, path) {
  if (text === "") {
    return [];
  }
  const lines = text.split("\n");
  if (lines.pop() !== "") {
    throw new Error(`${path}: the last line must end with a newline`);
  }
  lines.forEach((line, index) => {
    if (!VERSION.test(line)) {
      throw new Error(`${path} line ${index + 1}: ${JSON.stringify(line)} is not a version`);
    }
  });
  return lines;
}

export function readAbandoned(cwd, path = ABANDONED) {
  try {
    return parseAbandoned(readFileSync(`${cwd}/${path}`, "utf8"), path);
  } catch (error) {
    if (error.code === "ENOENT") {
      return [];
    }
    throw error;
  }
}

function tagNotes(cwd, env, tag) {
  const message = git(cwd, env, "for-each-ref", `refs/tags/${tag}`, "--format=%(contents)");
  const signature = SIGNATURE_START.exec(message);
  return endLine(signature ? message.slice(0, signature.index) : message);
}

function resumed({ cwd, env, tag, previous }) {
  const version = tag.slice(1);
  return {
    version,
    notes: tagNotes(cwd, env, tag),
    prerelease: isPrerelease(version),
    resume: true,
    sha: git(cwd, env, "rev-parse", "--verify", `refs/tags/${tag}^{commit}`).trim(),
    previous,
  };
}

function hasMissing({ crates, npm, githubRelease }) {
  return crates.length > 0 || npm || githubRelease;
}

export async function nextRelease({ cwd, env, repositoryUrl, branch, abandoned, missing, signers = SIGNERS }) {
  const reachable = releaseTags(cwd, env);
  if (reachable.length === 0) {
    throw new Error(
      `no v* tag is reachable from HEAD; push the signed seed tag ${SEED} on a commit of main first ` +
      `(CONTRIBUTING.md, "Releasing"), so the first release is 0.1.0`,
    );
  }
  function verifyIncompleteTag(tag) {
    const commit = git(cwd, env, "rev-parse", "--verify", `refs/tags/${tag}^{commit}`).trim();
    const problem = tagProblem({ cwd, env, tag, commit, signers, branch });
    if (problem) {
      throw new Error(`${tag} was never a release: ${problem}. A repository admin must delete the protected tag.`);
    }
  }

  for (const version of abandoned) {
    if (git(cwd, env, "tag", "--list", `v${version}`).trim() === "") {
      throw new Error(`${ABANDONED}: ${version} has no tag v${version}`);
    }
  }
  const [newest, before] = reachable.filter((tag) => tag !== SEED && !abandoned.includes(tag.slice(1)));

  if (newest && hasMissing(await missing(newest))) {
    verifyIncompleteTag(newest);
    const unfinished = before && await missing(before);
    if (unfinished && hasMissing(unfinished)) {
      verifyIncompleteTag(before);
      const items = [...unfinished.crates];
      if (unfinished.npm) items.push(NPM_PACKAGE);
      const steps = [];
      if (items.length > 0) steps.push("publish the missing packages from the tagged commit");
      if (unfinished.githubRelease) {
        items.push(`GitHub release ${before}`);
        steps.push(`run gh release create ${before} --verify-tag`);
      }
      throw new Error(
        `${before} is missing ${items.join(", ")}. To finish it by hand, ${steps.join(", then ")}. ` +
        `To abandon it, add ${before.slice(1)} to ${ABANDONED} in a pull request.`,
      );
    }
    return resumed({ cwd, env, tag: newest, previous: before ? before.slice(1) : null });
  }

  delete process.env.GH_TOKEN;
  const releaseEnv = { ...env };
  delete releaseEnv.GH_TOKEN;
  const { default: semanticRelease } = await import("semantic-release");
  const preset = "conventionalcommits";
  const result = await semanticRelease(
    {
      branches: [branch],
      repositoryUrl,
      tagFormat: "v${version}",
      dryRun: true,
      ci: false,
      plugins: [
        ["@semantic-release/commit-analyzer", { preset, releaseRules: releaseRules(reachable[0].slice(1)) }],
        ["@semantic-release/release-notes-generator", { preset }],
      ],
    },
    { cwd, env: releaseEnv, stdout: process.stderr, stderr: process.stderr },
  );
  if (!result || !result.nextRelease) {
    return null;
  }
  const { version, notes } = result.nextRelease;
  return {
    version,
    notes: endLine(notes),
    prerelease: isPrerelease(version),
    resume: false,
    sha: git(cwd, env, "rev-parse", "--verify", "HEAD").trim(),
    previous: newest ? newest.slice(1) : null,
  };
}

if (import.meta.main) {
  const usage = "next.mjs [--branch <name>]";
  const { values } = commandLine(usage, { branch: { type: "string", default: "main" } });
  if (!BRANCH.test(values.branch)) {
    usageError(usage, `${JSON.stringify(values.branch)} is not a branch name`);
  }
  const cwd = process.cwd();
  const env = process.env;
  try {
    const release = await nextRelease({
      cwd,
      env,
      repositoryUrl: git(cwd, env, "remote", "get-url", "origin").trim(),
      branch: values.branch,
      abandoned: readAbandoned(cwd),
      missing: (tag) => missingForTag({ cwd, env, version: tag.slice(1), ref: `refs/tags/${tag}` }),
    });
    process.stdout.write(`${JSON.stringify(release)}\n`);
  } catch (error) {
    console.error(`next: ${error.message}`);
    process.exit(1);
  }
}
