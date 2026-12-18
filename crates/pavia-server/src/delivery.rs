//! Notification delivery across the sessions of an endpoint (§13.1, §13.8).
//!
//! Each endpoint has one registry, one set of client declarations and one list of offered codecs.
//! A handler uses its endpoint's values for every recipient. A single-session notification uses
//! the target session's negotiated codec. All other routes must pass the endpoint's full codec list.
//!
//! Before publishing, the sender encodes the complete value once for every distinct offered
//! codec on a fan-out or just the session's codec for a single session.

use std::fmt;
use std::sync::Arc;

use pavia_proto::data::{Codec, EncodeError, Value};
use pavia_proto::session_id::SessionId;

use crate::broker::Envelope;
use crate::encoded::admit;
use crate::methods::{ClientMethods, MethodName, notify_declared};
use crate::sessions::{Registry, Target};

/// The registry, declarations and codec rules for one endpoint.
pub(crate) struct Delivery {
  /// The registry shared by every session of the endpoint.
  pub(crate) registry: Registry,
  /// The client methods that incoming handlers may notify.
  pub(crate) client: Arc<ClientMethods>,
  /// The endpoint's distinct offered codecs in preference order.
  codecs: Vec<Codec>,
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
  pub(crate) fn new(registry: Registry, client: Arc<ClientMethods>, offered: &[Codec]) -> Self {
    let mut codecs = Vec::new();
    for &codec in offered {
      if !codecs.contains(&codec) {
        codecs.push(codec);
      }
    }
    Self {
      registry,
      client,
      codecs,
    }
  }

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
    let broker = self.registry.broker();
    let value = Value::Array(arguments);
    let data = if let Some(id) = target.single_session() {
      if target.excludes(id) {
        return Ok(());
      }
      match broker.locate(id).await {
        Ok(Some(location)) => admit(&value, &[location.codec], 0)?,
        Ok(None) => return Ok(()),
        Err(error) => {
          tracing::warn!(
            session = sender.map(SessionId::as_str),
            method = method.as_str(),
            %error,
            "could not locate the notification recipient"
          );
          return Ok(());
        }
      }
    } else {
      admit(&value, &self.codecs, 0)?
    };
    let envelope = Envelope {
      origin: broker.node(),
      id: self.registry.next_message(),
      target: target.clone(),
      method: method.clone(),
      data,
    };
    if let Err(error) = broker.publish(envelope).await {
      tracing::warn!(
        session = sender.map(SessionId::as_str),
        method = method.as_str(),
        %error,
        "could not publish the notification"
      );
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests;
