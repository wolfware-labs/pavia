//! Pavia server runtime: a WebSocket endpoint, one task per session, the session and method registries and
//! authentication hooks.
//!
//! Panic isolation requires `panic = "unwind"`, the default. With `panic = "abort"`, a panic in
//! a handler, authorizer or authenticator ends the process. The default panic hook prints each
//! panic in full to stderr before the runtime catches it. The session's log limits do not apply
//! to that output. Only the application should install a process-wide hook with [`std::panic::set_hook`].
//!
//! See the crate README for its place in the workspace.
#![forbid(unsafe_code)]

/// The contract crate, re-exported so that a server depends on `pavia-server` alone: `#[derive(Contract)]`, the type
/// system and the manifest.
pub use pavia_contract as contract;
/// The protocol crate, re-exported so that a server depends on `pavia-server` alone: values, errors, status codes,
/// stream shapes and the session configuration.
pub use pavia_proto as proto;

#[doc(hidden)]
pub mod __private {
  pub use crate::methods::registration::register_typed;
}

pub mod auth;
mod broker;
mod delivery;
mod encoded;
pub mod manifest;
pub mod methods;
pub mod session;
mod session_id;
pub mod sessions;
#[cfg(test)]
mod test_support;
pub mod websocket;
