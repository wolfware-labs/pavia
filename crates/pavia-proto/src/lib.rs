//! Sans-IO core of the Pavia protocol: framing, streams, session state, sequencing.
//!
//! See the crate README for its place in the workspace.
//!
//! [`error`] and [`registry`] are public because the session drivers in other crates match on
//! [`error::Outcome`] and convert the registry codes. [`data`] is public because handlers receive
//! and return data-section values. [`stream`] is public so a driver can reject a frame on the
//! wrong kind of stream as soon as it decodes one, and so a method registry can record each
//! method's [`stream::Shape`]. [`session`] is the state machine every driver runs, and
//! [`negotiate`] and [`caps`] hold its version, codec and capability selection, which clients
//! share. [`session_id`] is the format of the public session ID. [`contract`] holds the contract
//! fingerprint a server configures and a driver reports on a mismatch. [`user_id`] validates
//! the authenticated user ID a driver supplies. The wire layer stays private.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod caps;
pub mod contract;
pub mod data;
pub mod error;
pub mod frame;
pub mod negotiate;
pub mod registry;
pub mod session;
pub mod session_id;
pub mod stream;
pub mod user_id;

#[cfg(not(fuzzing))]
mod wire;
#[cfg(fuzzing)]
pub mod wire;
