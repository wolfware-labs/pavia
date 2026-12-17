//! Routing between the nodes of one endpoint (§13.8).

use std::fmt::Debug;
use std::pin::Pin;

use pavia_proto::data::Codec;
use pavia_proto::session_id::SessionId;
use thiserror::Error;

use crate::encoded::Encoded;
use crate::methods::MethodName;
use crate::sessions::{GroupName, Target, UserId};

pub(crate) mod memory;

/// An internal routing key. Names in different variants never share a topic.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Topic {
  All,
  Group(GroupName),
  User(UserId),
  Session(SessionId),
}

/// The identity of one node in the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeId(pub(crate) u64);

/// A send number unique to the originating node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MessageId(pub(crate) u64);

/// One send, before any session assigns its sequence number.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Envelope {
  #[cfg_attr(not(test), expect(dead_code, reason = "only a remote receiver checks the origin"))]
  pub(crate) origin: NodeId,
  #[cfg_attr(not(test), expect(dead_code, reason = "only a remote receiver needs the message ID"))]
  pub(crate) id: MessageId,
  pub(crate) target: Target,
  pub(crate) method: MethodName,
  pub(crate) data: Encoded,
}

/// The owner and negotiated codec of a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Location {
  pub(crate) node: NodeId,
  pub(crate) codec: Codec,
}

/// A lookup or publication failed before delivery.
#[derive(Debug, Error)]
pub(crate) enum BrokerError {
  #[cfg_attr(not(test), expect(dead_code, reason = "the in-memory broker cannot lose its connection"))]
  #[error("broker unavailable")]
  Unavailable,
}

pub(crate) type Publishing<'a> = Pin<Box<dyn Future<Output = Result<(), BrokerError>> + Send + 'a>>;
pub(crate) type Locating<'a> = Pin<Box<dyn Future<Output = Result<Option<Location>, BrokerError>> + Send + 'a>>;

/// Routes sends and tracks the topics with local recipients.
///
/// The registry calls `subscribe` and `unsubscribe` under its lock, in membership order.
/// Neither may block or call back into the registry. Take the registry lock before any
/// broker lock used by those methods. Release such locks before calling [`crate::sessions::Local`].
pub(crate) trait Broker: Send + Sync + Debug {
  fn node(&self) -> NodeId;

  fn subscribe(&self, topic: &Topic);

  fn unsubscribe(&self, topic: &Topic);

  /// Delivers once to each node interested in any of the target's topics.
  fn publish(&self, envelope: Envelope) -> Publishing<'_>;

  /// Returns `None` for an unknown or ended session.
  fn locate<'a>(&'a self, session: &'a SessionId) -> Locating<'a>;
}
