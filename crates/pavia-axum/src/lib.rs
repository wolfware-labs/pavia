//! Mount a Pavia WebSocket endpoint and its contract path in an axum router.
//!
//! Merge [`router`] into the application. [`serve()`] supplies [`Peer`] and bounds the wait for
//! each HTTP request head.
//! [`pavia_server::websocket::Endpoint::respond`] handles both paths and fills the
//! [`pavia_server::auth::RequestContext`] for upgrades. Give every endpoint a fresh
//! [`pavia_server::sessions::Registry`] so notifications stay on that endpoint.
//!
//! Upgrades carrying `Origin` get 403 by default. Set
//! [`pavia_server::websocket::Config::with_origins`] with the
//! [`pavia_server::origin::AllowedOrigins`] for each mount. Proxies and middleware
//! must preserve all `Origin` fields unchanged. A missing field bypasses this
//! check. Authenticate clients separately.
//!
//! ```no_run
//! use axum::Router;
//! use pavia_axum::{router, serve};
//! use pavia_server::proto::session::ValidConfig;
//! use pavia_server::auth::{AllowAll, Permissive};
//! use pavia_server::service::{Services, service};
//! use pavia_server::sessions::Registry;
//! use pavia_server::websocket::{Config, Endpoint};
//! use std::sync::Arc;
//! use std::time::Duration;
//! use tokio::net::TcpListener;
//!
//! #[service(rename = "chat")]
//! trait Chat {
//!   async fn echo(&self, text: String) -> String;
//! }
//!
//! struct Echo;
//!
//! impl Chat for Echo {
//!   async fn echo(&self, text: String) -> String {
//!     text
//!   }
//! }
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let sessions = Registry::new();
//! let mut services = Services::new();
//! services.add(ChatService::new(Echo))?;
//! let services = Arc::new(services);
//! let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), move |transport| {
//!   let sessions = sessions.clone();
//!   let services = Arc::clone(&services);
//!   async move {
//!     pavia_server::session::run(transport, &sessions, &services, &Permissive, &Arc::new(AllowAll)).await;
//!   }
//! });
//! let app = Router::new().merge(router(endpoint));
//! let listener = TcpListener::bind("127.0.0.1:0").await?;
//! serve(listener, app, Duration::from_secs(10)).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The example matches the 10 seconds [`pavia_server::websocket::Config::new`] sets for
//! [`header_read_timeout`](pavia_server::websocket::Config::header_read_timeout).
//! Only the standalone server reads that field. [`serve()`] uses its timeout argument.
//!
//! On connections that [`serve()`] accepts, each endpoint applies its own
//! `slow_consumer_grace` to the contract, refusals and the 101 response, from the first
//! blocked write through flush. The handshake deadline also caps
//! the 101. Application routes keep hyper's write behavior. The host can set its own write
//! timeout by wrapping the accepted stream in a custom accept loop. Pipelined responses that
//! share a flush with a Pavia response share its bound.
//!
//! Middleware that keeps a replaced Pavia response body after that response was written bounds
//! the next response on the connection once. With pipelining, middleware that collects a Pavia
//! response body and then awaits can lose the bound while an earlier pipelined response is still
//! flushing. The client can then stall that one response on its own connection, no longer than it
//! can already stall a host route.
//!
//! Keep-alive continues past the handshake deadline. A late upgrade that gets a 101 closes
//! with `HANDSHAKE_TIMEOUT`.
//!
//! [`axum::serve()`] with connect info sets no request head timeout and supplies no
//! `Handover`, so Pavia responses have no write bound and the router logs one error per mount.
//! In a custom accept loop, call [`Peer::from_tcp`] on accept, wrap the stream with
//! [`pavia_server::websocket::HttpWrites::new`] and install `Extension(ConnectInfo(peer))`
//! and `Extension(handover)` on the router. Give hyper a timer and a request head timeout.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod mount;
mod peer;
mod serve;

pub use mount::router;
pub use peer::Peer;
pub use serve::serve;
