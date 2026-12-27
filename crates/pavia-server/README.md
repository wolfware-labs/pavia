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

This example serves `greeting/hello` at `ws://127.0.0.1:8080/rt` and declares the client notification `greeting/notice`.

```rust
use pavia_server::auth::{AllowAll, Permissive};
use pavia_server::origin::AllowedOrigins;
use pavia_server::service::{Services, client, service};
use pavia_server::proto::session::Config as SessionConfig;
use pavia_server::websocket::{Config, Endpoint};
use tokio::net::TcpListener;

#[service(rename = "greeting")]
trait Greeting {
  async fn hello(&self, name: String) -> String;
}

struct Greeter {
  prefix: String,
}

impl Greeting for Greeter {
  async fn hello(&self, name: String) -> String {
    format!("{}, {name}!", self.prefix)
  }
}

#[client(rename = "greeting")]
trait Events {
  #[pavia(notify)]
  fn notice(text: String);
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
  let mut services = Services::new();
  let greeter = Greeter { prefix: "Hello".into() };
  services.add(GreetingService::new(greeter))?.add(EventsClient)?;
  let config = SessionConfig::default().validate()?;
  let origins = AllowedOrigins::new(["http://localhost:5173"])?;
  let config = Config::new("/rt", &config).with_origins(origins);
  let endpoint = Endpoint::serving(config, services, Permissive, AllowAll);
  let listener = TcpListener::bind("127.0.0.1:8080").await?;
  endpoint.serve(listener).await?;
  Ok(())
}
```

Each call borrows the same `Greeter` through `&self`. Use `GreetingService::from(shared)` if you already have an `Arc<Greeter>`. A client declaration describes a method the peer implements. It adds no server handler.

Finish registration before calling `Endpoint::serving`. It takes ownership of the services and builds a fresh session registry with all the client declarations. Clone `endpoint.context()` to send from a background task. Inside a handler, borrow the same handle through `HandlerContext::endpoint()`.

The [axum guide](https://github.com/wolfware-labs/pavia/blob/main/crates/pavia-axum/README.md#share-application-state) shows how to share state with HTTP routes. The adapter's `router` accepts `H: websocket::Accept`. Existing `Endpoint::new` closures implement that trait automatically.

Method documentation stays private unless you add `#[pavia(docs)]` to a method or its trait. The trait setting publishes every method's literal docs in the manifest. Anyone who can reach a published manifest can read them.

`Permissive` and `AllowAll` accept every client in this example. Replace them with your own authentication and authorization hooks before you expose the endpoint. Disable TLS early data at the listener, or configure the terminating proxy to reject early requests or forward them with `Early-Data: 1` so the endpoint can refuse them with 425 Too Early. The `pavia_server::manifest` module exports the manifest of the registered methods, which [`pavia-cli`](https://crates.io/crates/pavia-cli) turns into a TypeScript client for [`@pavia/client`](https://www.npmjs.com/package/@pavia/client). A larger server with streams and server-initiated calls is the [`demo` example](https://github.com/wolfware-labs/pavia/blob/main/crates/pavia-server/examples/demo.rs).

## Upgrade request context

`Authenticator::authenticate` borrows a `RequestContext` after HELLO. In 0.3.0 the context no longer implements `Clone`, `UnwindSafe` or `RefUnwindSafe`. The server releases it when authentication ends, before WELCOME or REJECT. Copy only what you need later. Your application owns any copies it makes.

If a closure passed to `catch_unwind` captures `&RequestContext`, check that a panic cannot leave any captured state inconsistent, including state in extensions. Only then wrap the closure in `std::panic::AssertUnwindSafe`.

- `context.header("x-request-id")` returns the first value as bytes. Header names ignore case.
- `context.cookie("sid")` returns the first matching cookie across all `Cookie` fields. It skips an entire field if `HeaderValue::to_str` fails. A sibling subdomain's cookie can appear first. Validate the session and configure [browser origins](#browser-origins) when you use cookies.
- `context.extension::<RequestId>()` borrows a value that the HTTP host or middleware inserted. The host must bound the size of each extension, including any copies of request data. A cloned request `HeaderValue`, `Uri` or `HeaderMap` can keep the entire HTTP read buffer alive until authentication ends. A host that enables hyper's `preserve_header_case` keeps the buffer the same way. If you need data from the request, insert an owned value derived from it. A destructor that panics can prevent other extensions from being dropped. The server withholds the panic text of an extension destructor from its log, but Rust's default panic hook still prints it to stderr unless the application installs its own hook. Whether the server logs the drop panic and which close code the session ends with depend on when the drop happens. The rustdoc for `pavia_server::websocket::Endpoint::serving` lists each case. The server does log the panic message of your own authenticator, so keep credentials out of it.
- `context.peer()` returns the socket address the driver supplied, if available. Behind a proxy this can be the proxy's address. Never trust a client-supplied forwarding header.

The context's `Debug` output includes the peer and header names. Keep credentials out of URLs, logs and tracing fields. Never log header values, cookies or extension contents.

The server answers an otherwise valid upgrade with **431 Request Header Fields Too Large** if the headers exceed `auth::MAX_REQUEST_HEADER_BYTES` (64 KiB). Count each field's name and value in bytes plus 32 bytes, even for repeated names or empty values. This limit excludes extensions and contract requests. The host HTTP parser can reject the request earlier.

## Browser origins

By default, an upgrade with an `Origin` field gets **403 Forbidden** before the WebSocket handshake completes. To accept browsers, pass the origin of each trusted page to `AllowedOrigins::new` and set `Config::with_origins` on each endpoint. For example, a page served at `https://app.example/chat` needs the entry `https://app.example`. This protects a user's cookies when a page on another site tries to open a socket.

A request without `Origin` bypasses this check. Preserve every `Origin` field unchanged through proxies and middleware. Dropping the field bypasses the check, and repeated fields always get 403. Authenticate clients separately. Native clients should omit `Origin` or send an origin on the server's allow list.

- Use exact HTTP or HTTPS origins. Wildcards, credentials, paths (even a trailing slash), queries and fragments are invalid. One bad entry rejects the whole list. A webview or extension sending another scheme cannot connect. [#515](https://github.com/wolfware-labs/pavia/issues/515) tracks other schemes.
- Use a host name, decimal IPv4 or bracketed IPv6. Host labels may contain ASCII letters, digits, `-` and `_`, including hyphens at either end. The final label of a domain name cannot consist entirely of digits or of `0x` or `0X` followed by zero or more hexadecimal digits. Browsers [try to parse these hosts as IPv4 addresses](https://url.spec.whatwg.org/#concept-host-parser), so they reject `app.123` and `foo.0xab` but accept `123.0xab.example`. Supply international names as `xn--` labels. The server checks ASCII label syntax without decoding or validating Punycode. Entries and field values have a 267-byte limit.
- `AllowedOrigins::new` refuses the whole list with `InvalidOrigin` if an entry has a host name with an empty label (including a trailing dot), a label longer than 63 bytes, or more than 253 bytes in total.
- The server normalizes configured IP addresses and compares the entire field ignoring ASCII case. It accepts the default port with or without `:80` for HTTP or `:443` for HTTPS. Other ports must match exactly. Use decimal ports from 1 through 65535 without leading zeros. The server never repairs a received URL.
- Listing `null` trusts all opaque origins, including unrelated sandboxed pages. Leave it out unless you intend to trust them all.

For local development only, `AllowedOrigins::default().allow_loopback_for_development()` accepts HTTP and HTTPS pages on `localhost`, IPv4 `127.0.0.0/8` or `[::1]` on any valid port. This option excludes subdomains such as `app.localhost`. It is off by default. Never enable it on a deployed server, even behind a proxy that connects over loopback.

## Status

This is an early 0.x release: the API can change between releases.

- Website: [pavia.sh](https://pavia.sh)
- Repository: [wolfware-labs/pavia](https://github.com/wolfware-labs/pavia)
- Protocol spec: [spec/pavia-protocol.md](https://github.com/wolfware-labs/pavia/blob/main/spec/pavia-protocol.md)
- Roadmap: [ROADMAP.md](https://github.com/wolfware-labs/pavia/blob/main/ROADMAP.md)

## License

MIT OR Apache-2.0.
