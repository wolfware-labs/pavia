Closes #

## What

## Checklist

- [ ] Commits follow Conventional Commits and reference the capability ID or issue.
- [ ] Behavior changes are in `spec/pavia-protocol.md` and `vectors/` in this PR (or already merged), with a new snapshot under `spec/versions/`.
- [ ] A PR that finishes a capability ticks its line in `ROADMAP.md` and updates its sub-items under Features in `README.md`.
- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked`, and `scripts/check-deps.sh` pass with the toolchain pinned in `rust-toolchain.toml`.
- [ ] `pnpm typecheck`, `pnpm lint`, `pnpm test` and `node check-typescript-api.mjs` pass in `clients/typescript` (if touched).
- [ ] For each public API change, explain the effect on callers and how to migrate.
- [ ] New MUSTs have a vector or script.
