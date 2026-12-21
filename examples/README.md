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
The shared host sets `Config::with_origins` after binding. Browser upgrades must come from
`http://127.0.0.1` or `http://localhost` on the bound port. Clients without an `Origin` field
can connect.

If you supply a loopback listener to `pavia_examples::serve`, its numeric HTTP origin is
allowed. On port 80 both `http://[::1]` and `http://[::1]:80` work. Include any other port
explicitly, as in `http://[::1]:3210`. Only `127.0.0.1` and `::1` also accept `localhost`
on that port. Other loopback addresses such as `127.0.0.2` accept only their own numeric origin.

The separate `demo` and `ts-peer` servers in `crates/pavia-server/examples` run their pages
on independent ports. They enable the [development option](../crates/pavia-server/README.md#browser-origins)
only on loopback listeners. Never use that option in a deployment.
