# Contributing

Pavia is developed spec first. Read `spec/pavia-protocol.md` and `ROADMAP.md` before opening anything.

## Issues

Use the issue forms: a capability from the roadmap, a spec finding, or a bug. Capability issues are the unit of work; each has a roadmap ID like `C4.7` and belongs to a milestone.

Dependencies between issues are GitHub relationships, not text: a capability lists its prerequisites under "Blocked by" and is a sub-issue of its milestone tracker. An issue is ready to pick up when nothing blocks it.

## Pull requests

- One capability or one spec change per PR, referencing its issue.
- A behavior change lands in the spec and in `vectors/` with the code. Editing `spec/pavia-protocol.md` means cutting a new version; `spec/README.md` explains how and CI checks it.
- Commits follow Conventional Commits and are signed.
- Before pushing: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `scripts/check-deps.sh`; in `clients/typescript`: `pnpm typecheck`, `pnpm lint`, `pnpm test`, and, when you changed the client's behaviour, the browser specs (`packages/e2e/README.md`).
- The TypeScript client uses the pnpm version in `packageManager` (`clients/typescript/package.json`). The package scripts call `pnpm` again, so that version has to come first on your `PATH`: run `corepack enable` (add `--install-directory <dir>` when corepack's default folder is not writable or not first on `PATH`; the folder must already exist), or install pnpm 12 or later yourself. In `clients/typescript`, `pnpm --version` prints the pinned version. Corepack reads the pin from the nearest `packageManager` field above the current folder, and the repository root has none, so commands run from the root, such as `scripts/check-exit-criterion.sh`, get corepack's default pnpm instead; run `corepack install -g pnpm@<version>` once, with the version from `packageManager`, to make it that default. An older pnpm fails with `ERR_PNPM_UNSUPPORTED_ENGINE`. Dependency build scripts are refused unless the package is listed under `allowBuilds` in `pnpm-workspace.yaml`, and a PR that adds an entry says why the package needs its script.
- The fuzz crates under `crates/*/fuzz` keep lockfiles of their own, and CI fails when one is stale. After changing a crate's dependencies, refresh each fuzz lockfile:
  1. In the fuzz folder, run `cargo metadata --format-version 1 > /dev/null`. It adds what is missing, at the newest versions.
  2. For each crate the root `Cargo.lock` also holds at another version, run `cargo update -p <crate>@<fuzz version> --precise <root version>`, so the fuzz build uses the versions the workspace was tested with. Skip a crate an earlier command already moved (`zerocopy-derive` follows `zerocopy`).
  3. Commit the updated `Cargo.lock`.

## Review

Every pull request gets a Copilot code review on each push, against [`.github/copilot-instructions.md`](.github/copilot-instructions.md) and the path guides in `.github/instructions/`. A pull request merges only with Copilot's approval: a review with findings withholds it, and the pull request merges once the findings are fixed, the threads are resolved and Copilot approves a later push. Pull requests from outside contributors also need a maintainer's approval.

User guides live in the separate `wolfware-labs/pavia-docs` repository (created with #118 in M7); a behavior change that needs a guide update links the pavia-docs pull request from the pavia one.

## Design decisions

Decisions that shape more than one issue are recorded under `docs/design/` and linked from the issues they affect. Decisions local to one issue are recorded in that issue.

## License

Contributions are accepted under MIT OR Apache-2.0, the project's license.
