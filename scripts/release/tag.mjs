import { execFileSync } from "node:child_process";

import { COMMIT, SIGNERS, verifyTagArgs } from "./check-tag.mjs";
import { RELEASE_TAG, commandLine, usageError } from "./cli.mjs";

const usage = "tag.mjs <key-file> <version> <commit> <notes-file>";
const { positionals } = commandLine(usage, {}, 4);
const [key, version, commit, notes] = positionals;
const tag = `v${version}`;
if (!RELEASE_TAG.test(tag) || !COMMIT.test(commit)) usageError(usage, "expected a release version and full commit id");

try {
  const git = (...args) => execFileSync("git", args, { encoding: "utf8", timeout: 60_000 });
  const signing = ["-c", "gpg.format=ssh", "-c", `user.signingkey=${key}`];
  git(...signing, "tag", "-s", "--cleanup=verbatim", "-F", notes, tag, commit);
  git(...verifyTagArgs(SIGNERS, tag));
  git("-c", "credential.https://github.com.helper=!gh auth git-credential", "push", "origin", `refs/tags/${tag}`);
} catch (error) {
  console.error(`tag: ${error.message}`);
  process.exitCode = 1;
}
