use pavia_proto::session_id::SessionId;

use super::{Broker, Envelope, Locating, Location, NodeId, Publishing, Topic};
use crate::sessions::Local;

/// A single node whose local membership indexes already track its subscriptions.
#[derive(Debug)]
pub(crate) struct InMemory {
  pub(crate) node: NodeId,
  pub(crate) local: Local,
}

impl Broker for InMemory {
  fn node(&self) -> NodeId {
    self.node
  }

  fn subscribe(&self, _: &Topic) {}

  fn unsubscribe(&self, _: &Topic) {}

  fn publish(&self, envelope: Envelope) -> Publishing<'_> {
    Box::pin(async move {
      self.local.deliver(&envelope).await;
      Ok(())
    })
  }

  fn locate<'a>(&'a self, session: &'a SessionId) -> Locating<'a> {
    Box::pin(async move { Ok(self.local.codec(session).map(|codec| Location { node: self.node, codec })) })
  }
}
