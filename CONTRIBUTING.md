# Contributing

Pavia is developed spec first. Read `spec/pavia-protocol.md` and `ROADMAP.md` before opening anything.

## Issues

Use the issue forms: a capability from the roadmap, a spec finding, or a bug. Capability issues are the unit of work; each has a roadmap ID like `C4.7` and belongs to a milestone.

Dependencies between issues are GitHub relationships, not text: a capability lists its prerequisites under "Blocked by" and is a sub-issue of its milestone tracker. An issue is ready to pick up when nothing blocks it.

## Pull requests

- One capability or one spec change per PR, referencing its issue.
- A behavior change lands in the spec and in `vectors/` with the code. Editing `spec/pavia-protocol.md` means cutting a new version; `spec/README.md` explains how and CI checks it.
- Commits follow Conventional Commits and are signed.
- Before pushing, run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked`, `scripts/check-deps.sh` and `bash scripts/check-public-api.sh`.
  The [public API guide](docs/design/public-api.md) lists the pinned tools and explains when to use
  `PAVIA_UPDATE_PUBLIC_API=1`.
- From the repository root, run `bash scripts/test-script-levels.sh` and `node --test scripts/conformance.test.mjs`.
  See [Conformance](README.md#conformance) for the full `bash scripts/check-conformance.sh` run and its prerequisites.
- Use the compiler pinned in `rust-toolchain.toml` so trybuild renders diagnostics exactly as they appear in the snapshots.
- In `clients/typescript`, run `pnpm typecheck`, `pnpm lint`, `pnpm test` and `node check-typescript-api.mjs`.
  The pnpm scripts need the pnpm setup below. `node check-typescript-api.mjs` runs on Linux and Windows.
  When you change the client's behavior, also run the browser specs in `packages/e2e/README.md`.
- The TypeScript client uses the pnpm version in `packageManager` (`clients/typescript/package.json`). The package scripts call `pnpm` again, so that version has to come first on your `PATH`: run `corepack enable` (add `--install-directory <dir>` when corepack's default folder is not writable or not first on `PATH`; the folder must already exist), or install pnpm 12 or later yourself. In `clients/typescript`, `pnpm --version` prints the pinned version. An older pnpm fails with `ERR_PNPM_UNSUPPORTED_ENGINE`. Dependency build scripts are refused unless the package is listed under `allowBuilds` in `pnpm-workspace.yaml`, and a PR that adds an entry says why the package needs its script.
- The fuzz crates under `crates/*/fuzz` keep lockfiles of their own, and CI fails when one is stale. After changing a crate's dependencies, refresh each fuzz lockfile:
  1. In the fuzz folder, run `cargo metadata --format-version 1 > /dev/null`. It adds what is missing, at the newest versions.
  2. For each crate the root `Cargo.lock` also holds at another version, run `cargo update -p <crate>@<fuzz version> --precise <root version>`, so the fuzz build uses the versions the workspace was tested with. Skip a crate an earlier command already moved (`zerocopy-derive` follows `zerocopy`).
  3. Commit the updated `Cargo.lock`.

## Review

Every pull request gets a Copilot code review on each push, against [`.github/copilot-instructions.md`](.github/copilot-instructions.md) and the path guides in `.github/instructions/`. A pull request merges only with Copilot's approval: a review with findings withholds it, and the pull request merges once the findings are fixed, the threads are resolved and Copilot approves a later push. Pull requests from outside contributors also need a maintainer's approval.

User guides live in the separate `wolfware-labs/pavia-docs` repository; a behavior change that needs a guide update links the pavia-docs pull request from the pavia one.

## Design decisions

Decisions that shape more than one issue are recorded under `docs/design/` and linked from the issues they affect. Decisions local to one issue are recorded in that issue.

## Releasing

A release is started by hand. Nothing merges into a release on its own.

- **Starting it.** Run the `release` workflow on `main`. It computes the version from Conventional Commits since the last release tag. A `fix:` increments the patch version and a `feat:` increments the minor version. A breaking change also increments the minor version while the major version is 0. Changes that only update docs, CI, or chores do not start a release.
- **Checking the packages.** A pull request that touches the release files runs the same `build` job as a release. It stamps the version, verifies the Rust crates, builds the npm client, and checks the packed tarball. A dispatch on another branch also runs this dry run.
- **Approving it.** After the build succeeds, approve the job in the `release` environment. The approved job builds nothing. It checks the remote head of `main` and the release tags against the plan. If either changed, start a new run. A retry can reuse the signed tag for the planned commit when that tag is the only change.
- **What it publishes.** The job signs and verifies the tag, checks the npm tarball against the build's SHA-256 digest, and publishes `@pavia/client` with npm provenance. It then publishes missing crates in dependency order and creates the GitHub release. The workspace version on `main` stays at `0.0.0`.
- **The seed tag.** The first release counts from a signed `v0.0.0` tag on an existing `main` commit. Without a `v*` tag the workflow fails and says so.
- **After a failure or a rate limit.** When crates.io returns HTTP 429 with a retry time, the job waits and retries for up to eleven minutes in total. If a publish times out, the job counts it as done when the registry lists every requested version. If the next wait would exceed that budget, the job stops and names the missing crates. After the time in the registry message, choose **Re-run failed jobs** to reuse the original plan and build. The rerun skips crate and npm versions the registry already lists. A version is complete when its crates, npm package, and published GitHub release all exist.
- **Resuming from a fresh dispatch.** If `main` moved, dispatch the workflow again to finish the tagged version. It builds the tagged commit. If npm still needs publishing, the package carries provenance from the new run. When the dispatch commit differs from the tagged commit, the provenance identifies the dispatch commit even though the package was built from the tagged commit.
- **Giving a version up.** Tags are protected and cannot be moved. To abandon a tagged version that will not be finished, add its version on a line of its own to `scripts/release/abandoned.txt` in a pull request. The next release then counts from the commits after that tag.
- **The signing key.** The company keeps the release tag signing key in 1Password. The release workflow uses the private key from the `RELEASE_SIGNING_KEY` secret of the `release` environment. Before rotating the key, finish any incomplete release with **Re-run failed jobs**, or abandon it by adding its version on a line of its own to `scripts/release/abandoned.txt` in a pull request. Then update the `RELEASE_SIGNING_KEY` secret. Finally, open a pull request to replace the public key in `.github/release-signers` using OpenSSH's `allowed_signers` format.

## License

Contributions are accepted under MIT OR Apache-2.0, the project's license.
