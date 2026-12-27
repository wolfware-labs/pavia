# pavia-axum

Mount a Pavia endpoint in an axum router. The adapter supplies `Peer`, and `pavia-server` builds the authenticator's `RequestContext` from the upgrade request.

Each endpoint checks browser origins before upgrading. By default any upgrade carrying `Origin` gets 403. Set `Config::with_origins` separately on each mount with the [exact origins of trusted pages](../pavia-server/README.md#browser-origins). Preserve all `Origin` fields unchanged through middleware and proxies. A missing field bypasses this check. Authenticate clients separately. Keep the loopback development option off in deployments, including behind a local proxy.

Rules: The only crate that may name axum types in its public API.

## Authenticate a mounted request

A tower layer can insert a typed value in `request.extensions_mut()`. The authenticator can borrow it with `context.extension::<RequestId>()`, even across an await. When tower-http forwards an incoming `x-request-id`, its `RequestId` can share the request buffer. Cloning a request `HeaderValue`, `Uri`, `HeaderMap` or body `Bytes` can keep hyper's whole read buffer alive until authentication ends. Insert an owned value such as a `String` or a header rebuilt with `HeaderValue::from_bytes(v.as_bytes())`.

The server releases the [request context](../pavia-server/README.md#upgrade-request-context) before WELCOME or REJECT. Copy only the individual values you need to keep. Bound the data your middleware inserts. The 64 KiB upgrade header limit excludes extensions.

Use `context.peer()` for the socket peer, even if the request also carries `ConnectInfo<Peer>`. A client can supply its own forwarding headers.

The adapter enables axum's `original-uri` feature even when you disable axum's default features. The router inserts `OriginalUri` on every route where it is absent. The Pavia mount removes it before handing the request to the endpoint, so the context holds no URI. Other routes keep the extension. Derive what you need from the URI in middleware and insert it as an owned value.

Keep credentials out of URLs. The context's `Debug` output omits extension contents and header values. Keep them out of tracing fields too.

## Mount an endpoint

Build a separate set of services for each endpoint. Call `Services::add` before sharing the services between sessions.

The inline sample serves `chat/echo` and `admin/status` on separate endpoints alongside a health check.

```rust
use axum::{Router, extract::State, routing::get};
use pavia_axum::{router, serve};
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::proto::session::ValidConfig;
use pavia_server::service::{Services, service};
use pavia_server::websocket::{Config, Endpoint};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

#[service(rename = "chat")]
trait Chat {
  async fn echo(&self, text: String) -> String;
}

struct Echo;

impl Chat for Echo {
  async fn echo(&self, text: String) -> String {
    text
  }
}

#[service(rename = "admin")]
trait Admin {
  async fn status(&self) -> String;
}

struct AppState {
  health: String,
  status: String,
}

struct Health {
  state: Arc<AppState>,
}

impl Admin for Health {
  async fn status(&self) -> String {
    self.state.status.clone()
  }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
  let state = Arc::new(AppState { health: "ok".into(), status: "ready".into() });
  let endpoint = |path, services| {
    Endpoint::serving(Config::new(path, &ValidConfig::default()), services, Permissive, AllowAll)
  };
  let mut chat = Services::new();
  chat.add(ChatService::new(Echo))?;
  let mut admin = Services::new();
  admin.add(AdminService::new(Health { state: Arc::clone(&state) }))?;
  let app = Router::new()
    .route("/health", get(async |State(state): State<Arc<AppState>>| state.health.clone()))
    .merge(router(endpoint("/rt", chat)))
    .merge(router(endpoint("/admin/rt", admin)))
    .with_state(state);
  let listener = TcpListener::bind("127.0.0.1:0").await?;
  serve(listener, app, Duration::from_secs(10)).await?;
  Ok(())
}
```

Run [the two-endpoint example](examples/two_endpoints.rs) from the workspace root with `cargo run -p pavia-axum --example two_endpoints`. It prints a loopback address and serves `chat/echo` at `/rt` and `admin/status` at `/admin/rt`. Both endpoints accept anonymous clients. The path name `/admin/rt` grants no protection.

A plain GET to either endpoint returns 426. Each endpoint also reserves a contract path, such as `/rt/.well-known/pavia/contract`. The inline sample leaves publication disabled, so that path returns 404. The runnable example uses `Config::with_manifest` on both endpoints. Anyone who can reach either contract path can read the contract before authentication.

## Share application state

Build the service with its dependencies before calling `Services::add`. In the example, `Health` owns a clone of the same `Arc<AppState>` that `Router::with_state` gives to the HTTP route. The route extracts `State`. Each RPC borrows the service through `&self`, even after a reconnect. To test a handler without a socket, construct the service with fake dependencies and call the trait method directly.

`Endpoint::serving` takes the completed services and creates a fresh session registry. Clones of that endpoint share its sessions. A send to `Target::all()` through `HandlerContext::endpoint()` stays on that endpoint, even if another service shares the application state. For background sends, clone `endpoint.context()` before mounting. Set `Config::max_groups` to limit group memberships per session. Zero disables joins.

Keep per-session data separate from the shared service ([#112](https://github.com/wolfware-labs/pavia/issues/112)). Authentication and authorization still apply to each client. For mutable state, release a `std::sync::Mutex` guard before any `.await`. Holding it across a suspension makes the future fail the handler's `Send` bound. A panic while holding the lock can poison it, so handle the error on the next lock attempt.

In 0.3.0 the router takes `H: pavia_server::websocket::Accept`. Existing transport closures passed to `Endpoint::new` implement it automatically. If you specify the generic arguments explicitly, use `router::<(), _>(endpoint)` for an app with no missing state.

## Paths

`router` uses the configured path literally, including braces and a trailing slash. Both `/rt` and `/rt/` give the contract the same path with one slash before `.well-known`. Use `merge` to keep the path unchanged. Nesting under `/api` strips that prefix before dispatch, so an endpoint configured at `/rt` is then available at `/api/rt`.

Use a leading slash and avoid segments starting with `:` or `*`. Invalid paths and conflicting routes panic at startup.

## Connection settings

`Peer` records the remote address and accept time and requests `TCP_NODELAY`. If the router receives no `ConnectInfo<Peer>`, it logs one error per mount and returns 500 on both paths. A plain `ConnectInfo<SocketAddr>` cannot supply the accept time. The session handshake deadline counts from accept.

Use `pavia_axum::serve(listener, app, head_timeout)` to set a request head timeout for every HTTP/1.1 route on the listener. The example uses 10 seconds, the default that `Config::new` sets for `Config::header_read_timeout`. Only `Endpoint::serve` and `Endpoint::serve_connection` read that field. Dropping the `serve` future stops new connections. Existing connection tasks continue.

On connections that `pavia_axum::serve` accepts, each endpoint applies its own `slow_consumer_grace` to the contract, refusals and the 101 response, from the first blocked write through flush. The handshake deadline also caps the 101.

Application routes keep hyper's write behavior. The host can set its own write timeout by wrapping the accepted stream in a custom accept loop. Pipelined responses that share a flush with a Pavia response share its bound.

Middleware that keeps a replaced Pavia response body after that response was written bounds the next response on the connection once. With pipelining, middleware that collects a Pavia response body and then awaits can lose the bound while an earlier pipelined response is still flushing. The client can then stall that one response on its own connection, no longer than it can already stall a host route.

The connection stays open for other routes past the handshake deadline. A late upgrade can still get a 101 if the write succeeds immediately. The WebSocket session then closes with `HANDSHAKE_TIMEOUT`.

In axum 0.8.9, `axum::serve(listener, app.into_make_service_with_connect_info::<Peer>())` sets no request head timeout and supplies no `Handover`, so Pavia responses have no write bound and the router logs one error per mount. `Config::header_read_timeout` does not apply there.

For a custom accept loop, follow [the server implementation](src/serve.rs). Call `Peer::from_tcp` on accept. Wrap the stream with `pavia_server::websocket::HttpWrites::new` and install both `Extension(ConnectInfo(peer))` and `Extension(handover)` on that connection's router. Set a timer and a request head timeout on hyper's HTTP/1 builder and enable upgrades.

Outside loopback development, use TLS. For in-process TLS, record the peer before the TLS handshake, disable early data and pass the resulting TLS stream to hyper. A proxy terminating TLS must reject early requests or forward them with `Early-Data: 1`. See [the crate boundaries](../../docs/design/sans-io.md) and [the protocol requirements](../../spec/pavia-protocol.md#41-common-requirements).

Part of the Pavia workspace; see the repository README for the layout and `docs/design/sans-io.md` for the crate boundaries.
