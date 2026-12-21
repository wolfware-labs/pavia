//! Lane 0, the control stream: the client's notifications, run one at a time in delivery order
//! (§9.1, §9.2).
//!
//! A NOTIFY is checked when it arrives and dropped with a log line when it names no `notify`
//! method or its arguments do not fit. The rest wait in order; each runs the authorizer and then
//! the handler, and the next starts only once that has completed. The next notification still
//! runs after a panic. The lane follows the [session's failure rules](super::failures).
//! A notification never gets an answer.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use pavia_proto::data::DataLimits;
use pavia_proto::frame::{MetaValue, Notify};
use pavia_proto::registry::{CloseCode, StatusCode};
use pavia_proto::session::ValidConfig;
use pavia_proto::session_id::SessionId;
use tokio::task::{JoinError, JoinSet};

use super::failures::{Caught, Failure, FailureLog, Fault, Scope};
use super::{Refusal, Refused, arguments, authorize};
use crate::auth::{Authorizer, MethodRequest};
use crate::methods::{Accepts, Handler, HandlerContext, HandlerError, Kind, MethodName, MethodRegistry, Yields};

pub(super) enum Notified {
  Done,
  Denied(Refusal),
  Status { code: StatusCode, msg: String },
  Closed,
  Faulted(Fault),
}

type Notifying = Pin<Box<dyn Future<Output = Notified> + Send>>;

const NOTIFY_ENTRY_BYTES: usize = 256;
const NOTIFY_META_ENTRY_BYTES: usize = 64;

fn notification_bytes(notify: &Notify) -> Option<usize> {
  let mut bytes = NOTIFY_ENTRY_BYTES
    .checked_add(notify.method.len())?
    .checked_add(notify.data.len())?;
  if let Some(meta) = &notify.meta {
    for (name, value) in meta {
      let len = match value {
        MetaValue::Text(text) => text.len(),
        MetaValue::Bytes(data) => data.len(),
      };
      bytes = bytes
        .checked_add(NOTIFY_META_ENTRY_BYTES)?
        .checked_add(name.as_str().len())?
        .checked_add(len)?;
    }
  }
  Some(bytes)
}

struct Waiting {
  method: MethodName,
  notifying: Notifying,
  bytes: usize,
}

pub(super) struct Lane {
  max_pending: usize,
  max_bytes: usize,
  queued_bytes: usize,
  waiting: VecDeque<Waiting>,
  running: JoinSet<Notified>,
  current: Option<MethodName>,
}

impl Lane {
  pub(super) fn new(config: &ValidConfig) -> Self {
    Self {
      max_pending: config.max_pending_notifications(),
      max_bytes: config.max_pending_notify_bytes(),
      queued_bytes: 0,
      waiting: VecDeque::new(),
      running: JoinSet::new(),
      current: None,
    }
  }

  fn check_capacity(&self, bytes: usize) -> Result<usize, CloseCode> {
    let total = self.queued_bytes.checked_add(bytes).ok_or(CloseCode::LimitExceeded)?;
    if self.waiting.len() >= self.max_pending || (!self.waiting.is_empty() && total > self.max_bytes) {
      return Err(CloseCode::LimitExceeded);
    }
    Ok(total)
  }

  pub(super) fn end(&mut self) {
    drop(std::mem::take(&mut self.running));
    drop(std::mem::take(&mut self.waiting));
    self.queued_bytes = 0;
    self.current.take();
  }

  pub(super) fn receive<Z: Authorizer + 'static>(
    &mut self,
    notify: Notify,
    methods: &MethodRegistry<Handler>,
    context: HandlerContext,
    limits: &DataLimits,
    authorizer: &Arc<Z>,
  ) -> Result<(), CloseCode> {
    let session = context.session_id().map(SessionId::as_str);
    let Some((name, method)) = methods
      .server_entry(&notify.method)
      .filter(|(_, method)| matches!(method.kind(), Kind::Notify))
    else {
      tracing::warn!(session, method = notify.method, "notification to an unknown method dropped");
      return Ok(());
    };
    let bytes = notification_bytes(&notify).ok_or(CloseCode::LimitExceeded)?;
    let total = self.check_capacity(bytes)?;
    let arguments = match arguments(&notify.data, context.codec(), limits, method) {
      Ok(arguments) => arguments,
      Err(refusal) => {
        tracing::warn!(
          session,
          method = name.as_str(),
          reason = refusal.msg,
          "notification with bad arguments dropped"
        );
        return Ok(());
      }
    };
    let (method_name, handler) = (name.clone(), method.handler().clone());
    let authorizer = Arc::clone(authorizer);
    let meta = notify.meta;
    let notifying = Box::pin(async move {
      let request = MethodRequest::new(context.principal(), &method_name, meta.as_ref(), &arguments);
      match authorize(&*authorizer, request, None).await {
        Ok(()) => {}
        Err(Refused::Denied(refusal)) => return Notified::Denied(refusal),
        Err(Refused::Faulted(fault)) => return Notified::Faulted(fault),
      }
      drop(meta);
      let (yields, accepts) = (Yields::closed(context.codec()), Accepts::closed(context.codec()));
      let running = Caught::start(Failure::HandlerPanic, None, || {
        handler.run(context, yields, accepts, arguments)
      });
      match running.await {
        Ok(Ok(_)) => Notified::Done,
        Ok(Err(HandlerError::Status(status))) => {
          let (code, msg, _, _) = status.into_parts();
          Notified::Status { code: code.into(), msg }
        }
        Ok(Err(HandlerError::Unexpected(error))) => Notified::Faulted(Fault::error(Failure::Unexpected, error)),
        Ok(Err(HandlerError::Closed)) => Notified::Closed,
        Err(fault) => Notified::Faulted(fault),
      }
    });
    self.waiting.push_back(Waiting {
      method: name.clone(),
      notifying,
      bytes,
    });
    self.queued_bytes = total;
    self.start_next();
    Ok(())
  }

  pub(super) async fn join(&mut self) -> Option<Result<Notified, JoinError>> {
    self.running.join_next().await
  }

  pub(super) fn finished(&mut self, session: Option<&str>, failures: &mut FailureLog, joined: Result<Notified, JoinError>) {
    let name = self.current.take().expect("a joined notification was started");
    let method = name.as_str();
    let outcome = joined.unwrap_or_else(|error| Fault::joined(error).map_or(Notified::Closed, Notified::Faulted));
    match outcome {
      Notified::Done | Notified::Closed => {}
      Notified::Denied(refusal) => {
        tracing::warn!(session, method, reason = refusal.msg, "notification not authorized, dropped");
      }
      Notified::Status { code, msg } => {
        tracing::warn!(session, method, code = ?code, msg, "notification handler returned an error");
      }
      Notified::Faulted(fault) => failures.report(session, Scope::Notification { method: &name }, &fault),
    }
    self.start_next();
  }

  fn start_next(&mut self) {
    if self.running.is_empty()
      && let Some(next) = self.waiting.pop_front()
    {
      self.queued_bytes -= next.bytes;
      self.current = Some(next.method);
      self.running.spawn(next.notifying);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn notification_queue_limits_refuse_a_byte_counter_overflow() {
    let mut lane = Lane::new(&ValidConfig::default());
    lane.queued_bytes = usize::MAX - 1;
    assert_eq!(lane.check_capacity(2), Err(CloseCode::LimitExceeded));
  }
}
