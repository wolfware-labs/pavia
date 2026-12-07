# @pavia/e2e

Private, test-only. Runs `@pavia/client` in Chromium, Firefox and WebKit against the Rust server
`crates/pavia-server/examples/ts-peer.rs`.

`playwright.config.mjs` starts two web servers for each run, both on ports the operating system picks, and reads each
address from the line the server prints: `ts-peer` (`cargo run`), and a Vite production build of `index.html` served by
`vite preview`. The page puts the scenarios of `src/` on `window.e2e`; the specs in `test/` call them through
`page.evaluate`. A test fails when the page raised an uncaught error.

## Run it

From `clients/typescript`:

```
pnpm install
pnpm --filter @pavia/e2e exec playwright install chromium firefox webkit
pnpm --filter @pavia/e2e run e2e
```

`--project=chromium` runs one engine. The first run builds `ts-peer`, which takes a few minutes; set
`CARGO_TARGET_DIR` to build elsewhere.

The engines need system libraries. On Debian and Ubuntu, `pnpm --filter @pavia/e2e exec playwright install-deps`
installs them; it runs `sudo` itself, so it needs a terminal where sudo can ask for a password.

## Add a scenario

Put the scenario in its own module under `src/`, add it to `SCENARIOS` in `src/main.ts` (the page puts that object on
`window.e2e`), and write the spec in `test/<area>.e2e.ts`. A spec file ends in `.e2e.ts`, so the workspace's vitest run never picks it up. The CI job
`ts-e2e` expects an exact number of passed tests: raise it in `.github/workflows/ci.yml` with each spec you add.
