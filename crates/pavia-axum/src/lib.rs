//! Mount a Pavia WebSocket endpoint and its contract path in an axum router.
//!
//! Merge [`router`] into the application and serve it with [`Peer`] as the connection information.
//! [`pavia_server::websocket::Endpoint::respond`] handles both paths and fills the
//! [`pavia_server::auth::RequestContext`] for upgrades. Give every endpoint a fresh
//! [`pavia_server::sessions::Registry`] so notifications stay on that endpoint.
//!
//! ```no_run
//! use axum::Router;
//! use pavia_axum::{Peer, router};
//! use pavia_proto::session::ValidConfig;
//! use pavia_server::auth::{AllowAll, Permissive};
//! use pavia_server::methods::MethodRegistry;
//! use pavia_server::sessions::Registry;
//! use pavia_server::websocket::{Config, Endpoint};
//! use std::sync::Arc;
//! use tokio::net::TcpListener;
//!
//! # async fn serve() -> std::io::Result<()> {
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
//! axum::serve(listener, app.into_make_service_with_connect_info::<Peer>()).await
//! # }
//! ```
//!
//! The HTTP server owns the request head timeout. For a bounded wait or in-process TLS,
//! use a custom accept loop with [`Peer::from_tcp`] and a hyper timer.

#![forbid(unsafe_code)]

mod mount;
mod peer;
mod serve;

pub use mount::router;
pub use peer::Peer;
pub use serve::serve;
