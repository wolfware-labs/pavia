# pavia-axum

Mount a Pavia endpoint in an axum router. The adapter supplies `Peer`, and `pavia-server` builds the authenticator's `RequestContext` from the upgrade request.

Rules: The only crate that may name axum types in its public API.

## Mount an endpoint

Build a `pavia_server::websocket::Endpoint` as you would for the standalone server. Merge one router per endpoint into your application. For example, given endpoints named `chat` and `admin` and a bound Tokio TCP listener, serve both alongside a health check.

```rust
use axum::{Router, routing::get};
use pavia_axum::{Peer, router};

let app = Router::new()
  .route("/health", get(|| async { "ok" }))
  .merge(router(chat))
  .merge(router(admin));
axum::serve(listener, app.into_make_service_with_connect_info::<Peer>()).await?;
```

Run [the two-endpoint example](examples/two_endpoints.rs) from the workspace root with `cargo run -p pavia-axum --example two_endpoints`. It prints a loopback address. Both endpoints accept anonymous clients. The path name `/admin/rt` grants no protection.

Give each endpoint its own `Registry::new()` and method registry. Clone the session registry only inside that endpoint's handler. A clone shares every session with the original. Sharing it between endpoints lets `Target::all()` reach clients on both. [#497](https://github.com/wolfware-labs/pavia/issues/497) tracks enforcement of one session registry per endpoint.

The example serves `chat/echo` at `/rt` and `admin/status` at `/admin/rt`. A plain GET to either returns 426. Each endpoint also reserves a contract path, such as `/rt/.well-known/pavia/contract`. It returns 404 by default. With `Config::with_manifest`, anyone who can reach the path can read the contract before authentication.

## Paths

`router` uses the configured path literally, including braces and a trailing slash. Both `/rt` and `/rt/` give the contract the same path with one slash before `.well-known`. Use `merge` to keep the path unchanged. Nesting under `/api` strips that prefix before dispatch, so an endpoint configured at `/rt` is then available at `/api/rt`.

Use a leading slash and avoid segments starting with `:` or `*`. Invalid paths and conflicting routes panic at startup.

## Connection settings

`Peer` records the remote address and accept time and requests `TCP_NODELAY`. If the router receives no `ConnectInfo<Peer>`, it logs one error per mount and returns 500 on both paths. A plain `ConnectInfo<SocketAddr>` cannot supply the accept time. The session handshake deadline counts from accept.

The HTTP server controls how long it waits for the request head. `Config::header_read_timeout` applies to `Endpoint::serve` and `Endpoint::serve_connection`. The workspace's axum 0.8.9 `serve` loop sets no hyper timer, so it leaves this wait unbounded.

To bound it, use a custom accept loop like [the one in the mount tests](tests/support/mod.rs). For each connection, call `Peer::from_tcp(&stream)?` as soon as you accept the socket. Add `Extension(ConnectInfo(peer))` to that connection's router. Wrap it in `TowerToHyperService` and set both `TokioTimer` and `header_read_timeout` on hyper's HTTP/1 builder. Serve the connection with `with_upgrades()`.

Outside loopback development, use TLS. For in-process TLS, record the peer before the TLS handshake, disable early data and pass the resulting TLS stream to hyper. A proxy terminating TLS must reject early requests or forward them with `Early-Data: 1`. See [the crate boundaries](../../docs/design/sans-io.md) and [the protocol requirements](../../spec/pavia-protocol.md#41-common-requirements).

Part of the Pavia workspace; see the repository README for the layout and `docs/design/sans-io.md` for the crate boundaries.
