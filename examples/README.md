# Run the examples

Install the web dependencies once with `pnpm install --frozen-lockfile` in `clients/typescript`.
From the repository root, start the [file upload example](upload/README.md) with

```sh
bash examples/run.sh upload
```

Open the URL the server prints. Press Ctrl-C to stop it.

The unpublished `pavia-examples` crate hosts the examples. No other crate may depend on it.
Each example supplies its own endpoint and page. The shared host in `src/` binds to a free port
on `127.0.0.1`, loads the built page once and serves only the exact paths for `/` and its assets.

The examples allow anonymous connections. A browser upgrade must come from
`http://127.0.0.1` or `http://localhost` on the bound port. Clients without an Origin header
can connect. When [#25](https://github.com/wolfware-labs/pavia/issues/25) adds an endpoint
setting for allowed origins, it can replace the host's axum middleware.

If you pass your own loopback listener to `pavia_examples::serve`, the browser origin must
match its HTTP address and port, such as `http://127.0.0.2:3210` or `http://[::1]:3210`.
The host accepts `localhost` only when the listener binds to `127.0.0.1`.
