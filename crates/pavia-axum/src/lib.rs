//! Mount a Pavia WebSocket endpoint and its contract path in an axum router.
//!
//! Merge [`router`] into the application and serve it with [`Peer`] as the connection information.

#![forbid(unsafe_code)]

mod mount;
mod peer;

pub use mount::router;
pub use peer::Peer;
