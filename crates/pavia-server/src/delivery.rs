//! Notification delivery across the sessions of an endpoint (§13.1, §13.8).
//!
//! Each endpoint has one registry, one set of client declarations and one list of offered codecs.
//! Use [`EndpointContext`] to send from any task. A handler can borrow its endpoint's handle.
//! A single-session notification uses the target session's negotiated codec. All other routes
//! must pass the endpoint's full codec list.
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
use crate::service::Services;
use crate::sessions::{CallError, CallOptions, GroupName, Registry, Target, TooManyGroups};
use crate::websocket;

/// Sends notifications and calls and manages group membership from any task.
///
/// Clone [the endpoint's handle](websocket::Endpoint::context) into a background task
/// or keep it in an axum handler's state.
/// A session handler can borrow the same handle through
/// [`HandlerContext::endpoint`](crate::methods::HandlerContext::endpoint).
/// Only the endpoint can create this handle.
///
/// ```compile_fail,E0624
/// let constructor = pavia_server::methods::EndpointContext::new;
/// ```
#[derive(Debug, Clone)]
pub struct EndpointContext(Arc<Delivery>);

impl EndpointContext {
  #[must_use]
  pub(crate) fn new(registry: Registry, services: &Services, endpoint: &websocket::Config) -> Self {
    Self(Arc::new(Delivery::new(
      registry,
      Arc::clone(services.registry.client_declarations()),
      endpoint.session().codecs(),
    )))
  }

  pub(crate) fn delivery(&self) -> &Delivery {
    &self.0
  }

  /// Borrows the registry to read this endpoint's sessions. Clones share the same registry.
  /// There is no public constructor for an independent registry.
  /// Use this handle's [`add_to_group`](Self::add_to_group), [`remove_from_group`](Self::remove_from_group)
  /// and [`call`](Self::call) to change group membership or call a client.
  ///
  /// Session IDs and user IDs grant no authority. A user ID from a client argument
  /// only selects sessions. Authorize the caller before using it with
  /// [`Registry::user_sessions`] or passing a selected session ID to [`Registry::get`]
  /// or [`Self::call`].
  #[must_use]
  pub fn sessions(&self) -> &Registry {
    &self.0.registry
  }

  /// Sends a NOTIFY to the live sessions selected by `target` (§13.1). Each receives it once.
  /// A missing or ended session receives nothing. Undeclared methods and wrong argument counts
  /// log a warning and return success without sending.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  ///
  /// All recipient queues are polled together. Each send waits at most one slow-consumer grace
  /// period for room. On expiry the recipient misses the notification and the sender requests
  /// a SLOW_CONSUMER close. The driver handles the request when it next polls the inbox. A write
  /// already in progress can delay that poll by up to one more grace period.
  ///
  /// The wait holds the calling task. In a CALL handler it also holds the caller's `max_calls` slot.
  /// Limit how often a client can start a fan-out since each recipient adds queue work.
  /// A client NOTIFY handler occupies the session's notification lane while its send waits,
  /// delaying every later notification from that client.
  /// Bound [`Target::sessions`] and [`Target::except`] lists built from client arguments. The target builds
  /// its exclusion set before locking. Resolution checks each candidate against that set under the registry lock.
  ///
  /// # Cancel safety
  ///
  /// Dropping this future leaves the notification queued for recipients already reached.
  ///
  /// # Errors
  ///
  /// [`EncodeError`] if any offered codec cannot represent the arguments within the peer depth
  /// limit (§12.3). A [single session](Target::session) uses its own codec. A refusal queues nothing.
  pub async fn notify(&self, target: &Target, method: &MethodName, arguments: Vec<Value>) -> Result<(), EncodeError> {
    self.notify_from(None, target, method, arguments).await
  }

  pub(crate) async fn notify_from(
    &self,
    sender: Option<&SessionId>,
    target: &Target,
    method: &MethodName,
    arguments: Vec<Value>,
  ) -> Result<(), EncodeError> {
    self.0.notify(target, method, arguments, sender).await
  }

  /// Adds a live session to `group`. Returns true for a new or repeated membership
  /// and false for an unknown or ended session.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  ///
  /// # Errors
  ///
  /// Returns [`TooManyGroups`] if a new membership would exceed the session's limit.
  pub fn add_to_group(&self, id: &SessionId, group: &GroupName) -> Result<bool, TooManyGroups> {
    self.0.registry.add_to_group(id, group)
  }

  /// Removes the session from `group`. Returns true only if it was a member.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  pub fn remove_from_group(&self, id: &SessionId, group: &str) -> bool {
    self.0.registry.remove_from_group(id, group)
  }

  /// Calls one session's client method and returns its answer (§8.8).
  /// With default options, the call fails with DEADLINE_EXCEEDED if it has no answer
  /// by [`DEFAULT_CALL_DEADLINE`](crate::sessions::DEFAULT_CALL_DEADLINE).
  /// Use [`CallOptions::without_deadline`] to wait for the answer without a deadline.
  /// A full call queue still holds the caller for at most one slow-consumer grace period.
  /// Session IDs are public and grant no authority. Authorize the caller before using a client-supplied ID.
  ///
  /// # Cancel safety
  ///
  /// Dropping the future before the answer cancels the call, sending CANCEL if the call is open.
  ///
  /// # Errors
  ///
  /// Returns NOT_FOUND with [`nx`](CallError::nx) for an unknown or ended session,
  /// or the errors of [`Handle::call`](crate::sessions::Handle::call).
  pub async fn call(
    &self,
    id: &SessionId,
    method: &MethodName,
    arguments: Vec<Value>,
    options: CallOptions,
  ) -> Result<Value, CallError<Value>> {
    self.0.registry.call(id, method, arguments, options).await
  }
}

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
