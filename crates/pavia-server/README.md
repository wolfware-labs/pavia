# pavia-server

The Tokio runtime for a Pavia server runs one task per WebSocket session. It provides a method registry, authentication hooks, and a session registry with group and user indexes. The server can call a client, notify sessions, users or groups, and export a contract manifest from the registered methods. Call `websocket::Config::with_manifest` to publish the manifest, including its documentation, at `{path}/.well-known/pavia/contract`. Publication is off by default.

On connections that the standalone server or `pavia_axum::serve` accepts, each endpoint applies its own `slow_consumer_grace` to the contract, refusals and the 101 response, from the first blocked write through flush. The handshake deadline also caps the 101. The standalone server also bounds HTTP errors that hyper sends before the first request. With `pavia_axum::serve`, application routes keep hyper's write behavior. Pipelined responses that share a flush with a Pavia response share its bound.

Middleware that keeps a replaced Pavia response body after that response was written bounds the next response on the connection once. With pipelining, middleware that collects a Pavia response body and then awaits can lose the bound while an earlier pipelined response is still flushing. The client can then stall that one response on its own connection, no longer than it can already stall a host route.

Plain `axum::serve` gives Pavia responses no write bound. A custom host can bound Pavia responses by wrapping the stream with `websocket::HttpWrites::new` and inserting the returned `Handover` into each request's extensions.

The server runs the session state machine of [`pavia-proto`](https://crates.io/crates/pavia-proto) and checks values against the types of [`pavia-contract`](https://crates.io/crates/pavia-contract).

It re-exports `pavia-proto` as `pavia_server::proto`, `pavia-contract` as `pavia_server::contract` and `pavia-codec` as `pavia_server::codec`. A server can use all three through `pavia-server`.

## Install

```sh
cargo add pavia-server
cargo add tokio --features rt-multi-thread,macros,net
```

## Example

A server with one call, `greeting/hello(name: string) -> string`, at `ws://127.0.0.1:8080/rt`:

```rust
use std::sync::Arc;

use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::methods::{Handler, HandlerError, MethodEntry, MethodRegistry};
use pavia_server::proto::data::Value;
use pavia_server::proto::session::Config as SessionConfig;
use pavia_server::session;
use pavia_server::sessions::Registry;
use pavia_server::websocket::{Config, Endpoint, Transport};
use tokio::net::TcpListener;

async fn hello(arguments: Vec<Value>) -> Result<Value, HandlerError> {
  let [Value::Text(name)] = arguments.as_slice() else {
    return Err(HandlerError::unexpected("greeting/hello takes one string"));
  };
  Ok(Value::Text(format!("Hello, {name}!")))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
  let mut methods = MethodRegistry::new();
  methods.register_server_method(
    "greeting/hello",
    MethodEntry::call(Handler::fallible(1, hello)).param::<String>("name").returns::<String>(),
  )?;
  let methods = Arc::new(methods);
  let sessions = Arc::new(Registry::new());
  let config = SessionConfig::default().validate()?;
  let endpoint = Endpoint::new(Config::new("/rt", &config), move |transport: Transport| {
    let methods = Arc::clone(&methods);
    let sessions = Arc::clone(&sessions);
    async move {
      session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
    }
  });
  let listener = TcpListener::bind("127.0.0.1:8080").await?;
  endpoint.serve(listener).await?;
  Ok(())
}
```

`Permissive` and `AllowAll` accept every client and are meant for examples and tests; replace them with your own authentication hooks before you expose the endpoint. The endpoint does not check the `Origin` header yet. An authenticator that trusts cookies must compare `context.header("origin")` on the `RequestContext` it receives with the application's allowed origins and reject any origin outside that list. A request without `Origin` comes from a non-browser client and is not subject to the allow-list (§4.1). An endpoint used only by browsers may also reject a request without `Origin`. Disable TLS early data at the listener, or configure the terminating proxy to reject early requests or forward them with `Early-Data: 1` so the endpoint can refuse them with 425 Too Early. The `pavia_server::manifest` module exports the manifest of the registered methods, which [`pavia-cli`](https://crates.io/crates/pavia-cli) turns into a TypeScript client for [`@pavia/client`](https://www.npmjs.com/package/@pavia/client). A larger server with streams and server-initiated calls is the [`demo` example](https://github.com/wolfware-labs/pavia/blob/main/crates/pavia-server/examples/demo.rs).

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
