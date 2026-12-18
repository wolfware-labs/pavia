# Run the examples

Install the web dependencies once with `pnpm install --frozen-lockfile` in `clients/typescript`.
From the repository root, run one of these commands.

| Example | Command |
| --- | --- |
| [Chat in rooms and whisper to a user](chat/README.md) | `bash examples/run.sh chat` |
| [Watch readings from a background task](dashboard/README.md) | `bash examples/run.sh dashboard` |
| [Upload a file and count its bytes](upload/README.md) | `bash examples/run.sh upload` |

Open the URL the server prints. Press Ctrl-C to stop it.

The unpublished `pavia-examples` crate hosts the examples. No other crate may depend on it.
Each example supplies its own endpoint and page. The shared host in `src/` binds to a free port
on `127.0.0.1`, loads the built page once and serves only the exact paths for `/` and its assets.

Dashboard and upload allow anonymous connections. Chat requires a public example credential.
A browser upgrade must come from
`http://127.0.0.1` or `http://localhost` on the bound port. Clients without an Origin header
can connect. When [#25](https://github.com/wolfware-labs/pavia/issues/25) adds an endpoint
setting for allowed origins, it can replace the host's axum middleware.

If you pass your own loopback listener to `pavia_examples::serve`, the host checks the
origin as a browser sends it. Omit port 80 for HTTP (`http://[::1]`) and include any
other port (`http://[::1]:3210`). Listeners on `127.0.0.1` and `::1` also accept
`localhost` under the same port rule. Other loopback addresses such as `127.0.0.2`
accept only their own numeric origin.
