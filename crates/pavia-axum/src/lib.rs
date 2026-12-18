//! Mount a Pavia WebSocket endpoint and its contract path in an axum router.
//!
//! Merge [`router`] into the application. [`serve()`] supplies [`Peer`] and bounds the wait for
//! each HTTP request head.
//! [`pavia_server::websocket::Endpoint::respond`] handles both paths and fills the
//! [`pavia_server::auth::RequestContext`] for upgrades. Give every endpoint a fresh
//! [`pavia_server::sessions::Registry`] so notifications stay on that endpoint.
//!
//! ```no_run
//! use axum::Router;
//! use pavia_axum::{router, serve};
//! use pavia_proto::session::ValidConfig;
//! use pavia_server::auth::{AllowAll, Permissive};
//! use pavia_server::methods::MethodRegistry;
//! use pavia_server::sessions::Registry;
//! use pavia_server::websocket::{Config, Endpoint};
//! use std::sync::Arc;
//! use std::time::Duration;
//! use tokio::net::TcpListener;
//!
//! # async fn run() -> std::io::Result<()> {
//! let sessions = Registry::new();
//! let methods = Arc::new(MethodRegistry::new());
//! let endpoint = Endpoint::new(Config::new("/rt", &ValidConfig::default()), move |transport| {
//!   let sessions = sessions.clone();
//!   let methods = Arc::clone(&methods);
//!   async move {
//!     pavia_server::session::run(transport, &sessions, &methods, &Permissive, &Arc::new(AllowAll)).await;
//!   }
//! });
//! let app = Router::new().merge(router(endpoint));
//! let listener = TcpListener::bind("127.0.0.1:0").await?;
//! serve(listener, app, Duration::from_secs(10)).await
//! # }
//! ```
//!
//! The example matches the 10 seconds [`pavia_server::websocket::Config::new`] sets for
//! [`header_read_timeout`](pavia_server::websocket::Config::header_read_timeout).
//! Only the standalone server reads that field. [`serve()`] uses its timeout argument.
//! [`axum::serve()`] leaves the wait unbounded. For in-process TLS, use a custom
//! accept loop with [`Peer::from_tcp`], a hyper timer and a request head timeout.

#![forbid(unsafe_code)]

mod mount;
mod peer;
mod serve;

pub use mount::router;
pub use peer::Peer;
pub use serve::serve;
