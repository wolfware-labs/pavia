import { execFileSync } from "node:child_process";

import { commandLine } from "./cli.mjs";

export const SIGNERS = ".github/release-signers";

const RELEASE_TAG = /^v\d+\.\d+\.\d+$/;
const COMMIT = /^[0-9a-f]{40}$/;
const BRANCH = /^[A-Za-z0-9][A-Za-z0-9._/-]*$/;

export function verifyTagArgs(signers, tag) {
  return ["-c", `gpg.ssh.allowedSignersFile=${signers}`, "verify-tag", `refs/tags/${tag}`];
}

export function tagProblem({ cwd, env, tag, commit, signers, branch }) {
  if (!RELEASE_TAG.test(tag)) {
    return `${JSON.stringify(tag)} is not a release tag name`;
  }
  if (!COMMIT.test(commit)) {
    return `${JSON.stringify(commit)} is not a full commit id`;
  }
  if (!BRANCH.test(branch)) {
    return `${JSON.stringify(branch)} is not a branch name`;
  }
  const git = (...args) => {
    try {
      return { ok: true, out: execFileSync("git", args, { cwd, env, encoding: "utf8", stdio: "pipe" }) };
    } catch (error) {
      return { ok: false, out: `${error.stdout ?? ""}${error.stderr ?? ""}` };
    }
  };
  const type = git("cat-file", "-t", `refs/tags/${tag}`);
  if (!type.ok) {
    return `${tag} does not exist`;
  }
  if (type.out.trim() !== "tag") {
    return `${tag} is not an annotated tag`;
  }
  const signature = git(...verifyTagArgs(signers, tag));
  if (!signature.ok) {
    return `${tag} carries no signature from a key in ${signers}: ${signature.out.trim()}`;
  }
  const [header] = git("cat-file", "tag", `refs/tags/${tag}`).out.split("\n\n", 1);
  if (!header.split("\n").includes(`tag ${tag}`)) {
    return `${tag} holds a tag object named otherwise`;
  }
  const target = git("rev-parse", `refs/tags/${tag}^{commit}`).out.trim();
  if (target !== commit) {
    return `${tag} points at ${target}, not at ${commit}`;
  }
  if (!git("merge-base", "--is-ancestor", target, branch).ok) {
    return `${tag} is not on ${branch}`;
  }
  return null;
}

if (import.meta.main) {
  const { values, positionals } = commandLine(
    "check-tag.mjs <tag> <commit> [--signers <file>] [--branch <ref>]",
    {
      signers: { type: "string", default: SIGNERS },
      branch: { type: "string", default: "origin/main" },
    },
    2,
  );
  const [tag, commit] = positionals;
  const problem = tagProblem({ cwd: process.cwd(), env: process.env, tag, commit, ...values });
  if (problem) {
    console.error(problem);
    process.exit(1);
  }
  console.log(`${tag}: signed, on ${values.branch}, at ${commit}`);
}
