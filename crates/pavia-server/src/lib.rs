//! Pavia server runtime: a WebSocket endpoint, one task per session, the session and method registries and
//! authentication hooks.
//!
//! Panic isolation requires `panic = "unwind"`, the default. With `panic = "abort"`, a panic in
//! a handler, authorizer or authenticator ends the process. The default panic hook prints each
//! panic in full to stderr before the runtime catches it. The session's log limits do not apply
//! to that output. Only the application should install a process-wide hook with [`std::panic::set_hook`].
//!
//! A typed stream error identifies where the value differs from its declared type.
//!
//! ```
//! fn location(error: &pavia_server::codec::TypedError) -> &str {
//!   error.at()
//! }
//! ```
//!
//! See the crate README for its place in the workspace.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The typed codec, re-exported so a server can name [`codec::TypedError`] in stream handlers.
pub use pavia_codec as codec;
/// The contract crate, re-exported so that a server depends on `pavia-server` alone: `#[derive(Contract)]`, the type
/// system and the manifest.
pub use pavia_contract as contract;
/// The protocol crate, re-exported so that a server depends on `pavia-server` alone: values, errors, status codes,
/// stream shapes and the session configuration.
pub use pavia_proto as proto;

#[doc(hidden)]
pub mod __private {
  pub use crate::methods::HandlerError;
  pub use crate::methods::accepts::Accepts;
  pub use crate::methods::raw::{Handler, Kind, MethodEntry, MethodRegistry};
  pub use crate::methods::registration::{
    Batch, register_client_method, register_server_method, register_service, register_typed,
  };
  pub use crate::methods::yields::Yields;
  pub use crate::service::Service;
  pub use crate::service::adapter::{Context, Failure, Input, Output, Settle, read_arguments};
  pub use crate::session::run;

  pub fn registry() -> crate::sessions::Registry {
    crate::sessions::Registry::new()
  }

  pub fn endpoint_context(
    registry: crate::sessions::Registry,
    services: &crate::service::Services,
    config: &crate::websocket::Config,
  ) -> crate::methods::EndpointContext {
    crate::methods::EndpointContext::new(registry, services, config)
  }
  pub use pavia_codec::to_value;
  pub use pavia_contract as contract;
  pub use pavia_proto::stream::Shape;
}

pub mod auth;
mod broker;
mod delivery;
mod encoded;
pub mod manifest;
pub mod methods;
pub mod origin;
pub mod service;
mod session;
mod session_id;
pub mod sessions;
#[cfg(test)]
mod test_support;
pub mod websocket;
