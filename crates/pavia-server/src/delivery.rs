//! Notification delivery across the sessions of an endpoint (§13.1, §13.8).
//!
//! Each endpoint has one registry, one set of client declarations and one list of offered codecs.
//! A handler uses its endpoint's values for every recipient. A single-session notification uses
//! the target session's negotiated codec. All other routes must pass the endpoint's full codec list.
//!
//! Resolution takes a snapshot under the registry lock. Admission checks the complete value
//! before any session is queued. Each codec in use shares one encoded data section.

use std::fmt;
use std::sync::Arc;

use futures_util::future::join_all;
use pavia_proto::data::{Codec, EncodeError, Value};
use pavia_proto::session_id::SessionId;

use crate::methods::{ClientMethods, MethodName, notify_declared};
use crate::sessions::{Recipient, Registry, Target};

mod encoded;
use encoded::Encoded;
pub(crate) use encoded::admit;

/// The registry, declarations and codec rules for one endpoint.
pub(crate) struct Delivery {
  /// The registry shared by every session of the endpoint.
  pub(crate) registry: Registry,
  /// The client methods that incoming handlers may notify.
  pub(crate) client: Arc<ClientMethods>,
  /// The endpoint's offered codecs in preference order.
  pub(crate) codecs: Vec<Codec>,
}

impl fmt::Debug for Delivery {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter
      .debug_struct("Delivery")
      .field("client", &self.client)
      .field("codecs", &self.codecs)
      .finish_non_exhaustive()
  }
}

impl Delivery {
  /// Checks a notification and submits it to its live recipients.
  pub(crate) async fn notify(
    &self,
    target: &Target,
    method: &MethodName,
    arguments: Vec<Value>,
    sender: Option<&SessionId>,
  ) -> Result<(), EncodeError> {
    if !notify_declared(&self.client, method, arguments.len(), sender) {
      return Ok(());
    }
    let recipients = self.registry.resolve(target);
    let mut needed = Vec::new();
    for recipient in &recipients {
      if !needed.contains(&recipient.codec) {
        needed.push(recipient.codec);
      }
    }
    let offered = if target.is_single_session() { &needed } else { &self.codecs };
    let encoded = admit(&Value::Array(arguments), offered, &needed, 0)?;
    enqueue(recipients, method, &encoded).await;
    Ok(())
  }
}

/// Polls all recipient queues together. A queue that closes after resolution drops its notification.
async fn enqueue(recipients: Vec<Recipient>, method: &MethodName, encoded: &Encoded) {
  join_all(recipients.into_iter().map(|recipient| async move {
    let data = encoded.get(recipient.codec).expect("admitted every recipient codec");
    let _ = recipient.handle.send_checked(method.as_str().to_owned(), data.clone()).await;
  }))
  .await;
}

#[cfg(test)]
mod tests;
