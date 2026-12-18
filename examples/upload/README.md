# Upload a file as a client stream

The page sends a file to `files/upload` over WebSocket. The server counts the bytes and returns the total.
It discards each chunk and never receives the file name.

## Run it

Install the workspace packages once with `pnpm install --frozen-lockfile` in `clients/typescript` using
the pnpm version pinned there. From the repository root, run

```sh
bash examples/run.sh upload
```

Open the loopback URL the server prints. Choose a 5 MiB file and click **Upload**. The result should read
`5242880 bytes received`. Try an empty file, then one larger than 8 MiB. The first returns zero. The second
gets `RESOURCE_EXHAUSTED` as soon as the server counts a byte past the limit. The server also rejects
non-byte items with `INVALID_ARGUMENT` and ends a call after 60 seconds with `DEADLINE_EXCEEDED`.

Ctrl-C or SIGTERM stops the process. Open sessions end without a CLOSE frame.

## Follow the bytes

- Cargo builds `upload/server.rs` as an example of the unpublished `pavia-examples` workspace crate.
  Each example has its own entry point and shares the host in `examples/src`. The launcher builds the
  page with Vite, then passes the build folder to the example. The host reads the files once.
- The async generator in `web/src/chunks.ts` reads `File.stream()` and yields slices of at most 32 KiB.
  The generated `FilesClient.upload` takes that async iterable and sends CALL, byte ITEMs and END.
  Per-stream credit paces the sender. The server's `accepts.next().await` loop keeps a single `u64`
  counter between items. The RESULT reaches TypeScript as a `bigint`.
- The host binds to `127.0.0.1` on a free port. It accepts anonymous users. For browser upgrades the
  axum layer accepts only the HTTP origins for that port on `127.0.0.1` and `localhost`. Clients without
  an Origin header can connect. When [#25](https://github.com/wolfware-labs/pavia/issues/25) supplies an
  endpoint setting, the host can pass its two origins there and remove the layer. Keep this example on
  loopback. A public service needs TLS, authentication and its own access policy.

## Check the contract and page

From the repository root, run `cargo test --locked -p pavia-examples --example upload`. The tests check
the counter, the committed manifest and the contract served at `/rt/.well-known/pavia/contract`.
After changing the registered methods, regenerate the manifest and then the client.

```sh
PAVIA_UPDATE_MANIFEST=1 cargo test -p pavia-examples --example upload keeps_the_committed_manifest_current
PAVIA_UPDATE_GENERATED=1 cargo test -p pavia-codegen --test example keeps_the_committed_examples_modules_current
```

With Playwright's browsers installed, run `pnpm --filter @pavia/upload-app run e2e` in `clients/typescript`.
The Chromium, Firefox and WebKit projects run the same four specs against one server. Three use the page.
The fourth sends a WebSocket upgrade with a foreign Origin and checks the HTTP 403 response directly.
